use std::path::PathBuf;

use alchitry_library::list_templates;
use gpui_kit::{
    AppContext, Context, Entity, TestAppContext, WindowHandle,
    base::Root,
    component::kbd::Kbd,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    services::{
        project::ProjectSession,
        settings::{KeymapPreset, RecentProject, SettingsStore, ToolSettings},
    },
    workspace::{
        WorkspaceShell,
        shortcuts::{effective_keystrokes, shortcut_by_id},
    },
};

use super::support::{TestDirectory, open_project_for_ui_test, workspace};

fn create_named_project(name: &str, folder: &str) -> (TestDirectory, PathBuf, String) {
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
        .unwrap();
    let board = template.compatible_boards[0];
    let session = ProjectSession::create(&template, name, board, directory.0.join(folder)).unwrap();
    (
        directory,
        session.info.path.clone(),
        board.name().to_owned(),
    )
}

fn workspace_with_settings(
    cx: &mut TestAppContext,
    settings: ToolSettings,
) -> (WindowHandle<Root>, Entity<WorkspaceShell>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::LabsTheme::from_settings(&settings).apply(cx);
        crate::workspace::register_keybindings(cx);
    });
    let mut shell = None;
    let window = cx.open_window(
        size(px(1400.), px(900.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| {
                WorkspaceShell::new_with_settings(SettingsStore::in_memory(settings), window, cx)
            });
            shell = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    (window, shell.unwrap())
}

#[gpui_kit::test]
fn welcome_screen_renders_actions_shortcuts_and_opens_new_project_dialog(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("welcome-panel").visible());
        assert!(window.find("welcome-logo").visible());
        assert!(window.find("welcome-new-project").visible());
        assert!(window.find("welcome-open-project").visible());
        assert!(window.find("welcome-recent-empty").visible());
        assert!(window.find("welcome-shortcuts-footer").visible());
        assert!(window.try_find("welcome-project-actions").is_none());

        // Keyboard shortcuts quick reference reflects active JetBrains preset.
        let os = cx.platform_info().os;
        let build_spec = shortcut_by_id("build.build_project").unwrap();
        let jetbrains_build = Kbd::format(
            &effective_keystrokes(build_spec, KeymapPreset::JetBrains, &Default::default(), os)[0],
        );
        assert_eq!(
            window.find("welcome-shortcut-build.build_project").label(),
            Some(format!("Build: {jetbrains_build}").as_str())
        );

        // Switching to VS Code preset updates the Welcome shortcuts footer.
        let vscode_settings = ToolSettings {
            keymap: KeymapPreset::VsCode,
            ..Default::default()
        };
        shell.update(cx, |shell, cx| {
            shell.apply_settings(vscode_settings, window, cx).unwrap();
        });
        window.render_frame(cx);
        let vscode_build = Kbd::format(
            &effective_keystrokes(build_spec, KeymapPreset::VsCode, &Default::default(), os)[0],
        );
        assert_eq!(
            window.find("welcome-shortcut-build.build_project").label(),
            Some(format!("Build: {vscode_build}").as_str())
        );

        // Light mode renders cleanly without panicking.
        crate::theme::LabsTheme::light().apply(cx);
        window.render_frame(cx);
        assert!(window.find("welcome-logo").visible());
        crate::theme::LabsTheme::dark().apply(cx);
        window.render_frame(cx);

        // Clicking New Project opens the New Project dialog.
        window.click("welcome-new-project", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("clicking New Project on Welcome screen should open dialog");
    cx.update_window(dialog, |_, window, cx| {
        window.click("close-window", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn welcome_screen_shows_project_quick_actions_when_no_tabs_are_open(cx: &mut TestAppContext) {
    let (_dir, path, _board) = create_named_project("Quick Actions", "quick_actions");
    let (window_handle, shell) = workspace(cx);
    let top_file = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx);
            });
            let top_file = shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .top_file
                .expect("template project should have a top file");
            window.render_frame(cx);
            assert_eq!(shell.read(cx).editor_panels.len(), 1);
            let panel_id = shell.read(cx).editor_panels[0].panel.entity_id().as_u64();
            window.click(("close-tab", panel_id), cx);
            top_file
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).editor_panels.is_empty());
        assert!(window.find("welcome-project-actions").visible());
        assert!(window.find("welcome-open-top-module").visible());
        assert!(window.find("welcome-new-lucid-file").visible());
        assert!(window.find("welcome-component-library").visible());

        // Clicking Open Top Module opens the top module in an editor tab.
        window.click("welcome-open-top-module", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(shell.read(cx).editor_panels.len(), 1);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(top_file));

        // Close tab again to test Component Library quick action.
        let panel_id = shell.read(cx).editor_panels[0].panel.entity_id().as_u64();
        window.click(("close-tab", panel_id), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("welcome-component-library", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("clicking Component Library on Welcome screen should open dialog");
    cx.update_window(dialog, |_, window, cx| {
        window.click("close-window", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn welcome_screen_opens_removes_and_handles_missing_recent_projects(cx: &mut TestAppContext) {
    let (_alpha_dir, alpha_path, alpha_board) = create_named_project("Alpha Project", "alpha");
    let (_beta_dir, beta_path, beta_board) = create_named_project("Beta Project", "beta");
    let missing_dir = TestDirectory::new();
    let missing_path = missing_dir.0.join("deleted_project/deleted_project.alp");

    let settings = ToolSettings {
        recent_projects: vec![
            RecentProject {
                path: missing_path.clone(),
                name: "Deleted Project".to_owned(),
                board: Some("Alchitry Cu".to_owned()),
            },
            RecentProject {
                path: alpha_path.clone(),
                name: "Alpha Project".to_owned(),
                board: Some(alpha_board.clone()),
            },
            RecentProject {
                path: beta_path.clone(),
                name: "Beta Project".to_owned(),
                board: Some(beta_board.clone()),
            },
        ],
        ..Default::default()
    };

    let (window_handle, shell) = workspace_with_settings(cx, settings);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("welcome-recent-project-0").visible());
        assert!(window.find("welcome-recent-missing-0").visible());
        assert!(window.find("welcome-recent-project-1").visible());
        assert!(window.find("welcome-recent-board-1").visible());
        assert!(window.find("welcome-recent-project-2").visible());

        // Clicking a missing recent project shows an inline missing notice and status message.
        window.click("welcome-recent-project-0", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).shared.session.borrow().is_none());
        assert!(window.find("welcome-missing-project-notice").visible());
        assert!(
            shell
                .read(cx)
                .shared
                .status
                .borrow()
                .contains("Project file not found")
        );

        // Removing the missing entry from the inline notice drops it cleanly.
        window.click("welcome-missing-remove", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(shell.read(cx).settings_store.recent_projects().len(), 2);
        assert!(window.try_find("welcome-missing-project-notice").is_none());

        // Removing Beta via the row's remove button removes it without opening a project.
        window.click("welcome-recent-remove-1", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let recents = shell.read(cx).settings_store.recent_projects();
        assert_eq!(recents.len(), 1);
        assert_eq!(recents[0].path, alpha_path);
        assert!(shell.read(cx).shared.session.borrow().is_none());

        // Clicking Alpha opens it.
        window.click("welcome-recent-project-0", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let session = shell.read(cx).shared.session.borrow();
        let session = session.as_ref().expect("Alpha Project should be open");
        assert_eq!(session.info.path, alpha_path);
        assert_eq!(session.info.name, "Alpha Project");
        assert!(!shell.read(cx).editor_panels.is_empty());
    })
    .unwrap();
}

#[gpui_kit::test]
fn application_menu_open_recent_submenu_opens_and_clears_recent_projects(cx: &mut TestAppContext) {
    let (_first_dir, first_path, first_board) = create_named_project("Menu First", "menu_first");
    let (_second_dir, second_path, second_board) =
        create_named_project("Menu Second", "menu_second");

    let settings = ToolSettings {
        recent_projects: vec![
            RecentProject {
                path: first_path.clone(),
                name: "Menu First".to_owned(),
                board: Some(first_board.clone()),
            },
            RecentProject {
                path: second_path.clone(),
                name: "Menu Second".to_owned(),
                board: Some(second_board.clone()),
            },
        ],
        ..Default::default()
    };

    let (window_handle, shell) = workspace_with_settings(cx, settings);
    let expected_first_label = format!("Menu First ({first_board})");

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let open_recent = window.find_by_label("Open Recent");
        window.click(open_recent.path().last().unwrap().clone(), cx);
        window.render_frame(cx);
        let first_item = window.find_by_label(&expected_first_label);
        window
            .within("submenu")
            .click(first_item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        {
            let session = shell.read(cx).shared.session.borrow();
            let session = session
                .as_ref()
                .expect("Menu First should open from Open Recent submenu");
            assert_eq!(session.info.path, first_path);
        }

        // Open the submenu again and clear recent projects.
        window.click("application-menu", cx);
        let open_recent = window.find_by_label("Open Recent");
        window.click(open_recent.path().last().unwrap().clone(), cx);
        window.render_frame(cx);
        let clear_item = window.find_by_label("Clear Recent Projects");
        window
            .within("submenu")
            .click(clear_item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).settings_store.recent_projects().is_empty());

        // Re-opening Open Recent now displays the empty placeholder item.
        window.click("application-menu", cx);
        let open_recent = window.find_by_label("Open Recent");
        window.click(open_recent.path().last().unwrap().clone(), cx);
        window.render_frame(cx);
        assert!(window.try_find_by_label("No Recent Projects").is_some());
    })
    .unwrap();
}
