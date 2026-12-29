use std::{fs, path::Path};

use alchitry_toolchain::{GitStore, InstallKind, OpenXc7Store, Store, TyStore, locate_git};
use gpui_kit::{
    AppContext, EntityInputHandler, Focusable, TestAppContext,
    base::Root,
    component::dock::PanelId,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    services::{
        git::{GitLineChangeKind, init_repo},
        settings::ToolSettings,
        toolchain::{Stores, ToolchainManager},
    },
    windows::SettingsWindow,
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn configure_test_git_identity(repo_dir: &Path) {
    let binary = locate_git().expect("git must be installed in the test environment");
    assert!(
        binary
            .command()
            .current_dir(repo_dir)
            .args(["config", "user.name", "Alchitry UI Test"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        binary
            .command()
            .current_dir(repo_dir)
            .args(["config", "user.email", "ui-test@alchitry.com"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        binary
            .command()
            .current_dir(repo_dir)
            .args(["config", "core.autocrlf", "false"])
            .status()
            .unwrap()
            .success()
    );
}

fn empty_stores(dir: &TestDirectory, use_host_env: bool) -> Stores {
    Stores {
        oss_cad_user: Store::at(dir.0.join("oss-cad"), InstallKind::User),
        oss_cad_dev: Store::at(dir.0.join("oss-cad-dev"), InstallKind::Dev),
        openxc7_user: OpenXc7Store::at(dir.0.join("openxc7"), InstallKind::User),
        openxc7_dev: OpenXc7Store::at(dir.0.join("openxc7-dev"), InstallKind::Dev),
        ty_user: TyStore::at(dir.0.join("ty")),
        git_user: GitStore::at(dir.0.join("git")),
        use_host_env,
    }
}

#[gpui_kit::test]
fn settings_toolchain_tab_shows_local_and_managed_git_installations(cx: &mut TestAppContext) {
    let dir = TestDirectory::new();

    // 1. Managed isolated Git install with an older version shows Update button and card.
    let isolated = empty_stores(&dir, false);
    let managed_bin = if cfg!(windows) {
        isolated.git_user.root().join("2.40.0/cmd/git.exe")
    } else {
        isolated.git_user.root().join("2.40.0/bin/git")
    };
    fs::create_dir_all(managed_bin.parent().unwrap()).unwrap();
    fs::write(&managed_bin, b"git").unwrap();

    let (main_window, shell) = workspace(cx);
    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let mut settings_view = None;
    let settings_window = cx.open_window(size(px(1000.), px(1100.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new_with_toolchain(
                shell_weak,
                main_any,
                ToolSettings::default(),
                ToolchainManager::with_stores(isolated),
                window,
                cx,
            )
        });
        settings_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let settings_view = settings_view.unwrap();

    cx.update_window(settings_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-open-source", cx);
        window.render_frame(cx);

        assert_eq!(settings_view.read(cx).section_title(), "External Tools");
        assert!(window.try_find("settings-toolchain-git-card").is_some());
        assert!(window.try_find("settings-toolchain-git-update").is_some());
        assert!(
            window
                .try_find("settings-toolchain-git-download-2.40.0")
                .is_some()
        );
    })
    .unwrap();

    // 2. Host-env detection shows locally installed Git from System PATH when present.
    if locate_git().is_some() {
        let host_stores = empty_stores(&dir, true);
        let shell_weak = shell.downgrade();
        let main_any = main_window.into();
        let host_window = cx.open_window(size(px(1000.), px(1100.)), |window, cx| {
            let view = cx.new(|cx| {
                SettingsWindow::new_with_toolchain(
                    shell_weak,
                    main_any,
                    ToolSettings::default(),
                    ToolchainManager::with_stores(host_stores),
                    window,
                    cx,
                )
            });
            Root::new(view, window, cx)
        });
        cx.update_window(host_window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("settings-section-open-source", cx);
            window.render_frame(cx);

            assert!(window.try_find("settings-toolchain-git-card").is_some());
            assert!(
                window
                    .try_find("settings-toolchain-git-external-source")
                    .is_some()
            );
        })
        .unwrap();
    }
}

fn fit_dialog_window(cx: &mut TestAppContext, dialog: gpui_kit::AnyWindowHandle) {
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let requested_size = cx
        .update_window(dialog, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(dialog, requested_size);
}

#[gpui_kit::test]
fn new_project_dialog_git_checkbox_defaults_checked_and_disables_with_tooltip_when_missing(
    cx: &mut TestAppContext,
) {
    if locate_git().is_none() {
        return;
    }

    // 1. When Git is available, checkbox is enabled and checked by default and creates a repo.
    let target_workspace = TestDirectory::new();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell
                .settings_store
                .set_workspace(target_workspace.0.clone());
            shell.begin_create_project(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let project_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new project dialog should open");
    fit_dialog_window(cx, project_dialog);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        let checkbox = window.find("new-project-create-git-repo");
        assert!(checkbox.visible());
        assert_ne!(checkbox.disabled(), Some(true));
        assert_eq!(checkbox.checked(), Some(true));
        window.click("create-project", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let created_project_dir = cx
        .update(|cx| shell.read(cx).project_directory())
        .expect("project should be created and opened");
    assert!(created_project_dir.join(".git").exists());
    let gitignore_path = created_project_dir.join(".gitignore");
    assert!(gitignore_path.is_file());
    let gitignore = fs::read_to_string(&gitignore_path).unwrap();
    assert!(
        gitignore
            .lines()
            .any(|line| line.trim() == "workspace.json"),
        "generated .gitignore should include workspace.json, got:\n{gitignore}"
    );
    let snapshot = cx.update(|cx| shell.read(cx).shared.git.borrow().snapshot.clone());
    assert!(
        snapshot.has_commits,
        "new project repo should have initial commit"
    );
    assert_eq!(snapshot.commits.len(), 1);
    assert_eq!(snapshot.commits[0].subject, "Project created");
    assert!(
        snapshot.files.is_empty(),
        "new project repo should start clean after initial commit, got: {:?}",
        snapshot.files
    );

    // 2. Unchecking the checkbox creates the project without initializing a Git repository.
    let no_git_workspace = TestDirectory::new();
    let (window_handle_unchecked, shell_unchecked) = workspace(cx);
    cx.update_window(window_handle_unchecked.into(), |_, window, cx| {
        shell_unchecked.update(cx, |shell, cx| {
            shell
                .settings_store
                .set_workspace(no_git_workspace.0.clone());
            shell.begin_create_project(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let unchecked_dialog = cx
        .update(|cx| shell_unchecked.read(cx).dialog_window)
        .expect("new project dialog should open");
    fit_dialog_window(cx, unchecked_dialog);
    cx.update_window(unchecked_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-project-create-git-repo", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("new-project-create-git-repo").checked(),
            Some(false)
        );
        window.click("create-project", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let created_without_git = cx
        .update(|cx| shell_unchecked.read(cx).project_directory())
        .expect("project without git should be created and opened");
    assert!(!created_without_git.join(".git").exists());

    // 3. When Git is unavailable, checkbox is unchecked, disabled, and shows a tooltip on hover.
    let empty_dir = TestDirectory::new();
    let (window_handle2, shell2) = workspace(cx);
    cx.update_window(window_handle2.into(), |_, window, cx| {
        shell2.update(cx, |shell, cx| {
            shell.toolchain_stores_override = Some(empty_stores(&empty_dir, false));
            shell.begin_create_project(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let disabled_dialog = cx
        .update(|cx| shell2.read(cx).dialog_window)
        .expect("new project dialog should open");
    fit_dialog_window(cx, disabled_dialog);
    cx.update_window(disabled_dialog, |_, window, cx| {
        window.render_frame(cx);
        let checkbox = window.find("new-project-create-git-repo");
        assert!(checkbox.visible());
        assert_eq!(checkbox.disabled(), Some(true));
        assert_eq!(checkbox.checked(), Some(false));
        window.hover("new-project-create-git-repo", cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn git_panel_init_diff_commit_branches_and_editor_gutter_bars(cx: &mut TestAppContext) {
    let Some(git_bin) = locate_git() else {
        return;
    };
    let (directory, project_path) = project();
    let project_dir = directory.0.join("project");
    let top_path = project_dir.join("source/alchitry_top.luc");
    let initial_source = "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8b0\n    }\n}\n";
    fs::write(&top_path, initial_source).unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        // Non-git project has no gutter decoration collection.
        let panel = shell.read(cx).editor_panels[0].panel.clone();
        assert!(!panel.read(cx).has_git_gutter_collection());

        // Select the Git tab in the bottom dock.
        let git_panel_id = PanelId::from(shell.read(cx).git_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(git_panel_id, window, cx);
            });
        });
        window.render_frame(cx);

        // Before init, the Git tab offers to initialize the repository.
        assert!(window.try_find("git-empty-no-repo").is_some());
        assert!(window.try_find("git-init-repo").is_some());
        window.click("git-init-repo", cx);
        window.render_frame(cx);

        assert!(project_dir.join(".git").exists());
        assert!(window.try_find("git-panel-root").is_some());
        assert!(window.try_find("git-diff-viewer").is_some());
        assert!(shell.read(cx).git_panel.read(cx).diff_file_count(cx) >= 1);
    })
    .unwrap();

    // Configure identity and make initial commit via the Git panel workflow.
    configure_test_git_identity(&project_dir);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.git_commit("Initial commit", cx).unwrap();
        });
        window.render_frame(cx);

        // Clean repo: 0 modified files, editor gutter collection is active with 0 line changes.
        assert!(shell.read(cx).shared.git.borrow().snapshot.files.is_empty());
        let editor_panel = shell.read(cx).editor_panels[0].panel.clone();
        assert!(editor_panel.read(cx).has_git_gutter_collection());
        assert!(editor_panel.read(cx).git_line_changes().is_empty());

        // Edit the open editor buffer: gutter markers update live before even committing!
        let editor = editor_panel.read(cx).editor.clone();
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        editor.update(cx, |state, cx| {
            let current = state.text().to_string();
            let start = current.find("8b0").expect("initial source contains 8b0");
            state.replace_text_in_range(
                Some(start..start + 3),
                "8hFF\n        // added line",
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_panel = shell.read(cx).editor_panels[0].panel.clone();
        let changes = editor_panel.read(cx).git_line_changes().to_vec();
        assert!(
            changes.iter().any(|c| c.kind == GitLineChangeKind::Modified),
            "expected Modified gutter marker, got {changes:?}"
        );
        assert!(
            changes.iter().any(|c| c.kind == GitLineChangeKind::Added),
            "expected Added gutter marker, got {changes:?}"
        );

        // Save all files so git status & diff reflect the modification.
        shell.update(cx, |shell, cx| {
            shell.shared.documents.borrow_mut().save_all().unwrap();
            shell.refresh_git_status(cx);
        });
        window.render_frame(cx);

        assert!(
            shell
                .read(cx)
                .shared
                .git
                .borrow()
                .snapshot
                .files
                .iter()
                .any(|f| f.path == "source/alchitry_top.luc")
        );
        assert_eq!(
            shell.read(cx).git_panel.read(cx).selected_path(),
            Some("source/alchitry_top.luc")
        );
        assert_eq!(shell.read(cx).git_panel.read(cx).diff_file_count(cx), 1);

        // Switch to Split diff mode and verify it renders cleanly.
        window.click("git-diff-mode-split", cx);
        window.render_frame(cx);

        // Commit the modification on the initial branch via the Git panel UI controls.
        let initial_branch = shell
            .read(cx)
            .shared
            .git
            .borrow()
            .snapshot
            .branch
            .clone()
            .unwrap();
        window.click("git-commit-input-wrap", cx);
        window.input("Update led output", cx);
        window.render_frame(cx);
        window.click("git-commit-submit", cx);
        window.render_frame(cx);
        assert!(shell.read(cx).shared.git.borrow().snapshot.files.is_empty());
        assert!(editor_panel.read(cx).git_line_changes().is_empty());

        // Create a new branch via the Git tab UI.
        window.click("git-new-branch-button", cx);
        window.render_frame(cx);
        window.input("feature-led", cx);
        window.click("git-new-branch-confirm", cx);
        window.render_frame(cx);

        assert_eq!(
            shell.read(cx).shared.git.borrow().snapshot.branch.as_deref(),
            Some("feature-led")
        );

        // Make a branch-specific commit on `feature-led`.
        fs::write(
            &top_path,
            "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8hAA\n    }\n}\n",
        )
        .unwrap();
        shell.update(cx, |shell, cx| {
            shell.refresh_git_status(cx);
            shell.git_commit("Branch commit", cx).unwrap();
        });
        window.render_frame(cx);

        // Open the branch switcher and switch back to the initial branch.
        window.click("git-branch-picker-button", cx);
        window.render_frame(cx);
        assert!(window.try_find("git-branch-menu").is_some());
        let target_branch_item = window.find_by_label(&initial_branch);
        window.click(target_branch_item.path().last().unwrap().clone(), cx);
        window.render_frame(cx);

        assert_eq!(
            shell.read(cx).shared.git.borrow().snapshot.branch.as_deref(),
            Some(initial_branch.as_str())
        );
        assert!(
            fs::read_to_string(&top_path)
                .unwrap()
                .contains("led = 8hFF")
        );
    })
    .unwrap();

    // Ensure init_repo helper also works cleanly standalone.
    let standalone_dir = TestDirectory::new();
    init_repo(&standalone_dir.0, &git_bin).unwrap();
    assert!(standalone_dir.0.join(".git").exists());
}

#[gpui_kit::test]
fn git_panel_virtualizes_large_modified_file_list(cx: &mut TestAppContext) {
    if locate_git().is_none() {
        return;
    }
    let (directory, project_path) = project();
    let project_dir = directory.0.join("project");
    let extra_dir = project_dir.join("extra");
    fs::create_dir_all(&extra_dir).unwrap();
    for idx in 0..250 {
        fs::write(
            extra_dir.join(format!("file_{idx:03}.txt")),
            format!("line {idx}\n"),
        )
        .unwrap();
    }

    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        let git_panel_id = PanelId::from(shell.read(cx).git_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(git_panel_id, window, cx);
            });
        });
        window.render_frame(cx);
        window.click("git-init-repo", cx);
        window.render_frame(cx);

        let file_count = shell.read(cx).shared.git.borrow().snapshot.files.len();
        assert!(file_count >= 250, "expected >= 250 files, got {file_count}");
        let rendered_rows = shell.read(cx).git_panel.read(cx).last_rendered_file_rows();
        assert!(
            rendered_rows > 0 && rendered_rows < 40,
            "expected virtualized file list to render only visible rows, rendered {rendered_rows} of {file_count}"
        );

        // Typing into commit message enables the Commit button without rendering all rows.
        assert_eq!(window.find("git-commit-submit").disabled(), Some(true));
        window.click("git-commit-input-wrap", cx);
        window.input("Initial import", cx);
        window.render_frame(cx);
        assert_ne!(window.find("git-commit-submit").disabled(), Some(true));
        let rendered_after_input = shell.read(cx).git_panel.read(cx).last_rendered_file_rows();
        assert!(
            rendered_after_input > 0 && rendered_after_input < 40,
            "expected virtualized rows after commit input, rendered {rendered_after_input}"
        );

        // Scrolling via SmoothScrollHandle shifts the virtualized window without rendering all rows.
        let (first_path, later_path) = {
            let git = shell.read(cx).shared.git.borrow();
            (
                git.snapshot.files[0].path.clone(),
                git.snapshot.files[100].path.clone(),
            )
        };
        assert!(
            window.try_find_by_label(&first_path).is_some(),
            "expected first visible row {first_path} to be rendered (rendered_rows={rendered_after_input})"
        );
        assert!(window.try_find_by_label(&later_path).is_none());
        let row_h = f32::from(shell.read(cx).git_panel.read(cx).file_row_height());
        let row_gap = f32::from(window.rem_size()) * 0.125;
        let scroll_y = px(-(99.5 * (row_h + row_gap)));
        shell
            .read(cx)
            .git_panel
            .read(cx)
            .scroll_file_list_to(scroll_y);
        window.render_frame(cx);
        let rendered_after_scroll = shell.read(cx).git_panel.read(cx).last_rendered_file_rows();
        assert!(
            rendered_after_scroll > 0 && rendered_after_scroll < 40,
            "expected virtualized rows after scroll, rendered {rendered_after_scroll}"
        );
        assert!(window.try_find_by_label(&first_path).is_none());
        assert!(
            window.try_find_by_label(&later_path).is_some(),
            "expected scrolled row {later_path} to be rendered (rendered_rows={rendered_after_scroll})"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn git_panel_branch_switch_error_opens_dialog_instead_of_toolbar_error(cx: &mut TestAppContext) {
    if locate_git().is_none() {
        return;
    }
    let (directory, project_path) = project();
    let project_dir = directory.0.join("project");
    let top_path = project_dir.join("source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8b0\n    }\n}\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));
    cx.run_until_parked();

    let initial_branch = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.git_init_repository(cx).unwrap();
            });
            configure_test_git_identity(&project_dir);
            shell.update(cx, |shell, cx| {
                shell.git_commit("Initial commit", cx).unwrap();
                let initial_branch = shell
                    .shared
                    .git
                    .borrow()
                    .snapshot
                    .branch
                    .clone()
                    .expect("initial branch");
                shell.git_create_branch("other-branch", cx).unwrap();
                fs::write(
                    &top_path,
                    "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8hAA\n    }\n}\n",
                )
                .unwrap();
                shell.refresh_git_status(cx);
                shell.git_commit("Other branch change", cx).unwrap();
                shell
                    .git_switch_branch(&initial_branch, window, cx)
                    .unwrap();
                initial_branch
            })
        })
        .unwrap();

    // Introduce an uncommitted edit in the open editor buffer that conflicts with `other-branch`.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let editor_panel = shell.read(cx).editor_panels[0].panel.clone();
        let editor = editor_panel.read(cx).editor.clone();
        editor.update(cx, |state, cx| {
            let current = state.text().to_string();
            let start = current.find("8b0").expect("initial branch contains 8b0");
            state.replace_text_in_range(Some(start..start + 3), "8h55", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let git_panel_id = PanelId::from(shell.read(cx).git_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.shared.documents.borrow_mut().save_all().unwrap();
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(git_panel_id, window, cx);
            });
            shell.refresh_git_status(cx);
        });
        window.render_frame(cx);

        // Attempt to switch to `other-branch` via the branch switcher UI.
        window.click("git-branch-picker-button", cx);
        window.render_frame(cx);
        let target_branch_item = window.find_by_label("other-branch");
        window.click(target_branch_item.path().last().unwrap().clone(), cx);
        window.render_frame(cx);

        // Error must not be crammed into the Git toolbar.
        assert!(window.try_find("git-error").is_none());
        assert_eq!(
            shell
                .read(cx)
                .shared
                .git
                .borrow()
                .snapshot
                .branch
                .as_deref(),
            Some(initial_branch.as_str())
        );
    })
    .unwrap();
    cx.run_until_parked();

    // Instead, a modal info dialog opens explaining the checkout error.
    let error_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("branch switch error should open a modal dialog");
    fit_dialog_window(cx, error_dialog);
    cx.run_until_parked();
    cx.update_window(error_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-message").is_some());
        assert!(window.try_find("confirmation-cancel").is_none());
        assert!(window.try_find_by_label("OK").is_some());
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn git_panel_history_displays_commits_and_supports_revert_and_reset_rollback(
    cx: &mut TestAppContext,
) {
    if locate_git().is_none() {
        return;
    }
    let (directory, project_path) = project();
    let project_dir = directory.0.join("project");
    let top_path = project_dir.join("source/alchitry_top.luc");
    let v1_source = "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8h01\n    }\n}\n";
    let v2_source = "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8h02\n    }\n}\n";
    let v3_source = "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8h03\n    }\n}\n";
    fs::write(&top_path, v1_source).unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));
    cx.run_until_parked();

    let (v1_oid, v2_oid, v3_oid) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.git_init_repository(cx).unwrap();
            });
            configure_test_git_identity(&project_dir);
            shell.update(cx, |shell, cx| {
                shell.git_commit("Commit v1", cx).unwrap();
                let v1 = shell
                    .shared
                    .git
                    .borrow()
                    .snapshot
                    .head_oid
                    .clone()
                    .expect("v1 oid");

                fs::write(&top_path, v2_source).unwrap();
                shell.refresh_git_status(cx);
                shell.git_commit("Commit v2", cx).unwrap();
                let v2 = shell
                    .shared
                    .git
                    .borrow()
                    .snapshot
                    .head_oid
                    .clone()
                    .expect("v2 oid");

                fs::write(&top_path, v3_source).unwrap();
                shell.refresh_git_status(cx);
                shell.git_commit("Commit v3", cx).unwrap();
                let v3 = shell
                    .shared
                    .git
                    .borrow()
                    .snapshot
                    .head_oid
                    .clone()
                    .expect("v3 oid");

                let git_panel_id = PanelId::from(shell.git_panel.entity_id());
                shell.output_dock_area.update(cx, |area, cx| {
                    area.select_panel(git_panel_id, window, cx);
                });
                (v1, v2, v3)
            })
        })
        .unwrap();

    // Verify Refresh button is removed and History tab shows commits + diff viewer.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("git-refresh-button").is_none());
        assert!(window.try_find("git-tab-changes").is_some());
        assert!(window.try_find("git-tab-history").is_some());

        window.click("git-tab-history", cx);
        window.render_frame(cx);

        assert!(window.try_find("git-commit-list").is_some());
        assert!(window.try_find("git-commit-diff-viewer").is_some());
        assert_eq!(
            shell.read(cx).git_panel.read(cx).selected_commit_oid(),
            Some(v3_oid.as_str())
        );
        assert!(shell.read(cx).git_panel.read(cx).commit_diff_file_count(cx) >= 1);
        // Reset to Here is disabled on clean HEAD.
        assert_eq!(window.find("git-commit-reset").disabled(), Some(true));

        // Select Commit v2 and verify selection and diff update.
        window.click(("git-commit-row", 1usize), cx);
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).git_panel.read(cx).selected_commit_oid(),
            Some(v2_oid.as_str())
        );
        assert_ne!(window.find("git-commit-reset").disabled(), Some(true));

        // Select HEAD (v3) and click Revert to undo v3 via a new revert commit.
        window.click(("git-commit-row", 0usize), cx);
        window.render_frame(cx);
        window.click("git-commit-revert", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let revert_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("revert confirmation dialog should open");
    fit_dialog_window(cx, revert_dialog);
    cx.run_until_parked();
    cx.update_window(revert_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-cancel").is_some());
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // After reverting v3, file contents match v2 and history now has 4 commits.
    assert_eq!(fs::read_to_string(&top_path).unwrap(), v2_source);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_panel = shell.read(cx).editor_panels[0].panel.clone();
        assert_eq!(
            editor_panel.read(cx).editor.read(cx).text().to_string(),
            v2_source,
            "open editor should reload reverted file contents"
        );
        {
            let commits = &shell.read(cx).shared.git.borrow().snapshot.commits;
            assert_eq!(commits.len(), 4);
            assert!(commits[0].subject.contains("Revert"));
            assert_eq!(commits[3].oid, v1_oid);
        }

        // Scroll to the initial commit (v1, now index 3) and click Reset to Here.
        shell
            .read(cx)
            .git_panel
            .read(cx)
            .scroll_commit_list_to(px(-120.));
        window.render_frame(cx);
        window.click(("git-commit-row", 3usize), cx);
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).git_panel.read(cx).selected_commit_oid(),
            Some(v1_oid.as_str())
        );
        window.click("git-commit-reset", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reset_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("reset confirmation dialog should open");
    fit_dialog_window(cx, reset_dialog);
    cx.run_until_parked();
    cx.update_window(reset_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-cancel").is_some());
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // After hard-resetting to v1, file contents and open editor match v1 and only v1 remains.
    assert_eq!(fs::read_to_string(&top_path).unwrap(), v1_source);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_panel = shell.read(cx).editor_panels[0].panel.clone();
        assert_eq!(
            editor_panel.read(cx).editor.read(cx).text().to_string(),
            v1_source,
            "open editor should reload reset file contents"
        );
        let commits = &shell.read(cx).shared.git.borrow().snapshot.commits;
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].oid, v1_oid);
        assert!(commits[0].is_head);
        assert_eq!(window.find("git-commit-reset").disabled(), Some(true));
    })
    .unwrap();
}
