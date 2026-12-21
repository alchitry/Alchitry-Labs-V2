use gpui_kit::{
    AppContext, EntityInputHandler, Focusable, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::services::settings::SettingsStore;

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn shortcuts_settings_search_record_conflict_clear_reset_and_persist(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    let mod_key = |key: &str| {
        if cfg!(target_os = "macos") {
            format!("cmd-{key}")
        } else {
            format!("ctrl-{key}")
        }
    };
    let save_default = mod_key("s");
    let undo_default = mod_key("z");
    let custom_wrap = mod_key("shift-w");
    let custom_undo = mod_key("u");

    let editor = cx
        .update_window(main_window.into(), |_, window, cx| {
            let editor = shell.update(cx, |shell, cx| {
                shell.settings_store = SettingsStore::load_from(settings_file.clone());
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.editor_panels[0].panel.read(cx).editor.clone()
            });
            window.render_frame(cx);
            window.click("application-menu", cx);
            let item = window.find_by_label("Settings…");
            window.click(item.path().last().unwrap().clone(), cx);
            editor
        })
        .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");

    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-shortcuts-search").is_some());
        assert!(
            window
                .try_find("settings-shortcut-row-file.open_project")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-shortcut-row-editor.undo")
                .is_some()
        );

        // Search filters rows by name.
        window.click("settings-shortcuts-search", cx);
        window.input("Toggle Editor Line Wrap", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-row-view.toggle_editor_line_wrap")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-shortcut-row-file.open_project")
                .is_none()
        );

        // Start recording, cancel with Escape, then test invalid bare key feedback.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_none()
        );

        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press("a", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_some()
        );

        // Assign the same shortcut as Save All Files to verify conflict detection.
        window.press(&save_default, cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_none()
        );
        assert!(
            window
                .try_find("settings-shortcut-conflict-view.toggle_editor_line_wrap")
                .is_some()
        );

        // Reassign to a unique shortcut; conflict should clear.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-conflict-view.toggle_editor_line_wrap")
                .is_none()
        );

        // Filter to Undo and rebind a built-in editor shortcut.
        window.click("settings-shortcuts-search", cx);
        window.press(&mod_key("a"), cx);
        window.press("backspace", cx);
        window.input("Undo", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-record-editor.undo", cx);
        window.render_frame(cx);
        window.press(&custom_undo, cx);
        window.render_frame(cx);

        // Filter to Open Project and clear its default binding.
        window.click("settings-shortcuts-search", cx);
        window.press(&mod_key("a"), cx);
        window.press("backspace", cx);
        window.input("Open Project", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-clear-file.open_project", cx);
        window.render_frame(cx);

        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file.clone());
    assert_eq!(
        reloaded
            .settings()
            .shortcuts
            .get("view.toggle_editor_line_wrap"),
        Some(&Some(custom_wrap.clone()))
    );
    assert_eq!(
        reloaded.settings().shortcuts.get("editor.undo"),
        Some(&Some(custom_undo.clone()))
    );
    assert_eq!(
        reloaded.settings().shortcuts.get("file.open_project"),
        Some(&None)
    );

    // Verify the custom workspace shortcut and custom editor shortcut both take effect live.
    cx.update_window(main_window.into(), |_, window, cx| {
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);

        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            shell.read(cx).shared.editor_line_wrap.get(),
            "custom workspace shortcut should toggle editor line wrap"
        );

        // Edit the buffer, verify old Undo shortcut no longer triggers, and new Undo shortcut does.
        let before = editor.read(cx).value().to_string();
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(
                Some(before.len()..before.len()),
                "\n// edited",
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert!(editor.read(cx).value().ends_with("// edited"));

        window.press(&undo_default, cx);
        window.render_frame(cx);
        assert!(
            editor.read(cx).value().ends_with("// edited"),
            "old default Undo shortcut should no longer undo after rebinding"
        );

        window.press(&custom_undo, cx);
        window.render_frame(cx);
        assert_eq!(
            editor.read(cx).value().to_string(),
            before,
            "custom Undo shortcut should undo the edit"
        );

        // Re-open Settings and reset all shortcuts back to defaults.
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should re-open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        window.click("settings-shortcuts-reset-all", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert!(reloaded.settings().shortcuts.is_empty());

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        let wrap_before = shell.read(cx).shared.editor_line_wrap.get();
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).shared.editor_line_wrap.get(),
            wrap_before,
            "removed custom shortcut should no longer fire after reset"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_cancel_discards_unsaved_changes(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);
    let custom_wrap = if cfg!(target_os = "macos") {
        "cmd-shift-w"
    } else {
        "ctrl-shift-w"
    };

    let editor = cx
        .update_window(main_window.into(), |_, window, cx| {
            let editor = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.editor_panels[0].panel.read(cx).editor.clone()
            });
            window.render_frame(cx);
            window.click("application-menu", cx);
            let item = window.find_by_label("Settings…");
            window.click(item.path().last().unwrap().clone(), cx);
            editor
        })
        .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        window.click("settings-shortcuts-search", cx);
        window.input("Toggle Editor Line Wrap", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(custom_wrap, cx);
        window.render_frame(cx);
        window.click("cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.press(custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            !shell.read(cx).shared.editor_line_wrap.get(),
            "canceled shortcut edit must not become active"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn next_and_previous_tab_shortcuts_cycle_tabs_and_are_customizable(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (main_window, shell) = workspace(cx);

    let (file_a, file_b, file_c) = cx
        .update_window(main_window.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let mut files: Vec<_> = shell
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
                let a = files.remove(0);
                let b = files.remove(0);
                let c = files.remove(0);
                shell.open_file(a, window, cx).unwrap();
                shell.open_file(b, window, cx).unwrap();
                shell.open_file(c, window, cx).unwrap();
                shell.open_file(a, window, cx).unwrap();
                (a, b, c)
            })
        })
        .unwrap();

    // Default ctrl-tab / ctrl-shift-tab cycle forward and backward with wrap-around.
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        window.press("ctrl-shift-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        window.press("ctrl-shift-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        // Open Settings and rebind Next Tab to ctrl-pagedown.
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        window.click("settings-shortcuts-search", cx);
        window.input("Next Tab", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-record-view.next_tab", cx);
        window.render_frame(cx);
        window.press("ctrl-pagedown", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        let active_editor = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == file_b)
            .unwrap()
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&active_editor.focus_handle(cx), cx);
        window.render_frame(cx);

        // Old default ctrl-tab no longer switches tabs.
        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        // New custom shortcut switches to the next tab.
        window.press("ctrl-pagedown", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));
    })
    .unwrap();
}
