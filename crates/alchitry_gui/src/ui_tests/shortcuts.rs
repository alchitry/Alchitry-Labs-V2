use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use gpui_kit::{
    AnyWindowHandle, AppContext, Entity, EntityInputHandler, Focusable, TestAppContext,
    WindowHandle,
    base::Root,
    component::input::EditorState,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{services::settings::SettingsStore, workspace::WorkspaceShell};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn open_settings_shortcuts_section(
    cx: &mut TestAppContext,
    main_window: WindowHandle<Root>,
    shell: &Entity<WorkspaceShell>,
) -> AnyWindowHandle {
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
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
    })
    .unwrap();
    dialog_window
}

fn setup_shortcuts_workspace(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    TestDirectory,
    PathBuf,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Entity<EditorState>,
) {
    let settings_dir = TestDirectory::new();
    let settings_file = settings_dir.0.join("gui_settings.json");
    let (proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);
    let editor = cx
        .update_window(main_window.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.settings_store = SettingsStore::load_from(settings_file.clone());
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.editor_panels[0].panel.read(cx).editor.clone()
            })
        })
        .unwrap();
    (
        settings_dir,
        proj_dir,
        settings_file,
        main_window,
        shell,
        editor,
    )
}

fn filter_shortcuts(window: &mut gpui_kit::Window, query: &str, cx: &mut gpui_kit::App) {
    window.click("settings-shortcuts-search", cx);
    window.press(&mod_key("a"), cx);
    window.press("backspace", cx);
    window.input(query, cx);
    window.render_frame(cx);
}

fn open_three_file_tabs(
    cx: &mut TestAppContext,
    main_window: WindowHandle<Root>,
    shell: &Entity<WorkspaceShell>,
    project_path: PathBuf,
) -> (FileId, FileId, FileId) {
    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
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
    .unwrap()
}

#[gpui_kit::test]
fn shortcuts_settings_search_filters_rows(cx: &mut TestAppContext) {
    let (_settings_dir, _proj_dir, _settings_file, main_window, shell, _editor) =
        setup_shortcuts_workspace(cx);
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);

    cx.update_window(dialog_window, |_, window, cx| {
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

        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_record_cancel_and_reject_invalid_bare_key(cx: &mut TestAppContext) {
    let (_settings_dir, _proj_dir, _settings_file, main_window, shell, _editor) =
        setup_shortcuts_workspace(cx);
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);

    cx.update_window(dialog_window, |_, window, cx| {
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);

        // Start recording and cancel with Escape.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_none()
        );

        // Recording a bare unmodified key displays validation feedback.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press("a", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_some()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_detects_and_clears_conflicts(cx: &mut TestAppContext) {
    let (_settings_dir, _proj_dir, _settings_file, main_window, shell, _editor) =
        setup_shortcuts_workspace(cx);
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    let save_default = mod_key("s");
    let custom_wrap = mod_key("shift-w");

    cx.update_window(dialog_window, |_, window, cx| {
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);

        // Assign the same shortcut as Save All Files to verify conflict detection.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_rebind_workspace_and_editor_actions_persist_and_fire_live(
    cx: &mut TestAppContext,
) {
    let (_settings_dir, _proj_dir, settings_file, main_window, shell, editor) =
        setup_shortcuts_workspace(cx);
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    let undo_default = mod_key("z");
    let custom_wrap = mod_key("shift-w");
    let custom_undo = mod_key("u");

    cx.update_window(dialog_window, |_, window, cx| {
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&custom_wrap, cx);
        window.render_frame(cx);

        // Rebind a built-in editor shortcut.
        filter_shortcuts(window, "Undo", cx);
        window.click("settings-shortcut-record-editor.undo", cx);
        window.render_frame(cx);
        window.press(&custom_undo, cx);
        window.render_frame(cx);

        // Clear a default binding.
        filter_shortcuts(window, "Open Project", cx);
        window.click("settings-shortcut-clear-file.open_project", cx);
        window.render_frame(cx);

        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_reset_all_restores_defaults_and_unregisters_custom_bindings(
    cx: &mut TestAppContext,
) {
    let (_settings_dir, _proj_dir, settings_file, main_window, shell, editor) =
        setup_shortcuts_workspace(cx);
    let custom_wrap = mod_key("shift-w");

    // Save a custom binding first.
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        !SettingsStore::load_from(settings_file.clone())
            .settings()
            .shortcuts
            .is_empty()
    );

    // Re-open Settings and reset all shortcuts back to defaults.
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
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
    let (_settings_dir, _proj_dir, _settings_file, main_window, shell, editor) =
        setup_shortcuts_workspace(cx);
    let custom_wrap = mod_key("shift-w");
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);

    cx.update_window(dialog_window, |_, window, cx| {
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        window.click("cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            !shell.read(cx).shared.editor_line_wrap.get(),
            "canceled shortcut edit must not become active"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn next_and_previous_tab_shortcuts_cycle_with_wrap_around(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (main_window, shell) = workspace(cx);
    let (file_a, file_b, file_c) = open_three_file_tabs(cx, main_window, &shell, project_path);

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
    })
    .unwrap();
}

#[gpui_kit::test]
fn next_tab_shortcut_can_be_rebound_in_settings(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (main_window, shell) = workspace(cx);
    let (file_a, file_b, _file_c) = open_three_file_tabs(cx, main_window, &shell, project_path);

    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        filter_shortcuts(window, "Next Tab", cx);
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
            .find(|entry| entry.panel.read(cx).file == file_a)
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
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        // New custom shortcut switches to the next tab.
        window.press("ctrl-pagedown", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_preset_defaults_to_jetbrains_and_switches_live_to_vscode(
    cx: &mut TestAppContext,
) {
    let (_settings_dir, _proj_dir, settings_file, main_window, shell, editor) =
        setup_shortcuts_workspace(cx);
    assert_eq!(
        cx.read(|cx| shell.read(cx).settings_store.settings().keymap),
        crate::services::settings::KeymapPreset::JetBrains
    );

    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        assert!(
            window
                .try_find("settings-shortcuts-preset-jetbrains")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-shortcuts-preset-vscode")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-shortcuts-preset-eclipse")
                .is_some()
        );
        assert!(window.try_find("settings-shortcuts-preset-xcode").is_some());
        assert!(window.try_find("settings-shortcuts-preset-emacs").is_some());

        // Customize a shortcut under JetBrains first to verify switching presets clears overrides.
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&mod_key("shift-w"), cx);
        window.render_frame(cx);

        // Switch to the VS Code preset and save.
        window.click("settings-shortcuts-preset-vscode", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert_eq!(
        reloaded.settings().keymap,
        crate::services::settings::KeymapPreset::VsCode
    );
    assert!(
        reloaded.settings().shortcuts.is_empty(),
        "switching keymap preset should clear custom overrides"
    );

    // VS Code's Toggle Editor Line Wrap (`alt-z`) is now live, while the discarded override is not.
    cx.update_window(main_window.into(), |_, window, cx| {
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);

        window.press(&mod_key("shift-w"), cx);
        window.render_frame(cx);
        assert!(
            !shell.read(cx).shared.editor_line_wrap.get(),
            "cleared JetBrains override must not fire after switching to VS Code preset"
        );

        window.press("alt-z", cx);
        window.render_frame(cx);
        assert!(
            shell.read(cx).shared.editor_line_wrap.get(),
            "VS Code preset shortcut `alt-z` should toggle editor line wrap"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_preset_cancel_discards_unsaved_preset_change(cx: &mut TestAppContext) {
    let (_settings_dir, _proj_dir, settings_file, main_window, shell, editor) =
        setup_shortcuts_workspace(cx);
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);

    cx.update_window(dialog_window, |_, window, cx| {
        window.click("settings-shortcuts-preset-vscode", cx);
        window.render_frame(cx);
        window.click("cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        SettingsStore::load_from(settings_file).settings().keymap,
        crate::services::settings::KeymapPreset::JetBrains
    );
    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press("alt-z", cx);
        window.render_frame(cx);
        assert!(
            !shell.read(cx).shared.editor_line_wrap.get(),
            "canceled VS Code preset must not activate `alt-z`"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_reset_restores_active_preset_defaults(cx: &mut TestAppContext) {
    let (_settings_dir, _proj_dir, settings_file, main_window, shell, editor) =
        setup_shortcuts_workspace(cx);
    let custom_wrap = mod_key("shift-w");

    // Select VS Code preset and override Toggle Editor Line Wrap.
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        window.click("settings-shortcuts-preset-vscode", cx);
        window.render_frame(cx);
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let saved = SettingsStore::load_from(settings_file.clone());
    assert_eq!(
        saved.settings().keymap,
        crate::services::settings::KeymapPreset::VsCode
    );
    assert_eq!(
        saved
            .settings()
            .shortcuts
            .get("view.toggle_editor_line_wrap"),
        Some(&Some(custom_wrap))
    );

    // Reset all restores VS Code's defaults while keeping VS Code selected.
    let dialog_window = open_settings_shortcuts_section(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        window.click("settings-shortcuts-reset-all", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert_eq!(
        reloaded.settings().keymap,
        crate::services::settings::KeymapPreset::VsCode
    );
    assert!(reloaded.settings().shortcuts.is_empty());

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.press("alt-z", cx);
        window.render_frame(cx);
        assert!(
            shell.read(cx).shared.editor_line_wrap.get(),
            "resetting under VS Code preset should restore `alt-z`"
        );
    })
    .unwrap();
}
