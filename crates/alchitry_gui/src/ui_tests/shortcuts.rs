use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use gpui_kit::{
    AnyWindowHandle, AppContext, Entity, EntityInputHandler, Focusable, TestAppContext,
    WindowHandle, base::Root, component::input::EditorState, test::TestWindowExt,
};

use crate::{
    services::{settings::SettingsStore, toolchain::Stores},
    windows::SettingsSection,
    workspace::WorkspaceShell,
};
use alchitry_toolchain::{GitStore, InstallKind, OpenXc7Store, Store, TyStore};

use super::support::{
    TestDirectory, fast_click, fast_press, fast_replace_input, open_project_for_ui_test, project,
    workspace,
};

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
        shell.update(cx, |shell, cx| {
            if shell.toolchain_stores_override.is_none() {
                let root = std::env::temp_dir().join("alchitry-gui-shortcuts-empty-stores");
                shell.toolchain_stores_override = Some(Stores {
                    oss_cad_user: Store::at(root.join("oss-cad"), InstallKind::User),
                    oss_cad_dev: Store::at(root.join("oss-cad-dev"), InstallKind::Dev),
                    openxc7_user: OpenXc7Store::at(root.join("openxc7"), InstallKind::User),
                    openxc7_dev: OpenXc7Store::at(root.join("openxc7-dev"), InstallKind::Dev),
                    ty_user: TyStore::at(root.join("ty")),
                    git_user: GitStore::at(root.join("git")),
                    use_host_env: false,
                });
            }
            shell.open_settings_at(SettingsSection::Shortcuts, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(dialog_window, |_, window, cx| {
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
    fast_replace_input(window, "settings-shortcuts-search", query, cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, "escape", cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_none()
        );

        // Recording a bare unmodified key displays validation feedback.
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, "a", cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &save_default, cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &custom_wrap, cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &custom_wrap, cx);

        // Rebind a built-in editor shortcut.
        filter_shortcuts(window, "Undo", cx);
        fast_click(window, "settings-shortcut-record-editor.undo", cx);
        fast_press(window, &custom_undo, cx);

        // Clear a default binding.
        filter_shortcuts(window, "Open Project", cx);
        fast_click(window, "settings-shortcut-clear-file.open_project", cx);

        fast_click(window, "save-settings", cx);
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

        fast_press(window, &custom_wrap, cx);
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

        fast_press(window, &undo_default, cx);
        assert!(
            editor.read(cx).value().ends_with("// edited"),
            "old default Undo shortcut should no longer undo after rebinding"
        );

        fast_press(window, &custom_undo, cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &custom_wrap, cx);
        fast_click(window, "save-settings", cx);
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
        fast_click(window, "settings-shortcuts-reset-all", cx);
        fast_click(window, "save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert!(reloaded.settings().shortcuts.is_empty());

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        let wrap_before = shell.read(cx).shared.editor_line_wrap.get();
        fast_press(window, &custom_wrap, cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &custom_wrap, cx);
        fast_click(window, "cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        fast_press(window, &custom_wrap, cx);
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

        fast_press(window, "ctrl-tab", cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        fast_press(window, "ctrl-tab", cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        fast_press(window, "ctrl-tab", cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        fast_press(window, "ctrl-shift-tab", cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        fast_press(window, "ctrl-shift-tab", cx);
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
        fast_click(window, "settings-shortcut-record-view.next_tab", cx);
        fast_press(window, "ctrl-pagedown", cx);
        fast_click(window, "save-settings", cx);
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
        fast_press(window, "ctrl-tab", cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        // New custom shortcut switches to the next tab.
        fast_press(window, "ctrl-pagedown", cx);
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
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &mod_key("shift-w"), cx);

        // Switch to the VS Code preset and save.
        fast_click(window, "settings-shortcuts-preset-vscode", cx);
        fast_click(window, "save-settings", cx);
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

        fast_press(window, &mod_key("shift-w"), cx);
        assert!(
            !shell.read(cx).shared.editor_line_wrap.get(),
            "cleared JetBrains override must not fire after switching to VS Code preset"
        );

        fast_press(window, "alt-z", cx);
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
        fast_click(window, "settings-shortcuts-preset-vscode", cx);
        fast_click(window, "cancel-settings", cx);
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
        fast_press(window, "alt-z", cx);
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
        fast_click(window, "settings-shortcuts-preset-vscode", cx);
        filter_shortcuts(window, "Toggle Editor Line Wrap", cx);
        fast_click(
            window,
            "settings-shortcut-record-view.toggle_editor_line_wrap",
            cx,
        );
        fast_press(window, &custom_wrap, cx);
        fast_click(window, "save-settings", cx);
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
        fast_click(window, "settings-shortcuts-reset-all", cx);
        fast_click(window, "save-settings", cx);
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
        fast_press(window, "alt-z", cx);
        assert!(
            shell.read(cx).shared.editor_line_wrap.get(),
            "resetting under VS Code preset should restore `alt-z`"
        );
    })
    .unwrap();
}
