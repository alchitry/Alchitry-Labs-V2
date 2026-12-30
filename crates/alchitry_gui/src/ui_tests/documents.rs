use std::{fs, path::PathBuf};

use alchitry_boards::Board;
use alchitry_library::list_templates;
use alchitry_project::{FileRole, NewFileKind, create_project_file, set_project_board};
use gpui_kit::{
    AppContext, EntityInputHandler, Focusable, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::services::document::ExternalFileState;

use super::support::{
    TestDirectory, fast_click, fast_input, fast_press, open_project_for_ui_test, project, workspace,
};

fn blinker_project() -> (TestDirectory, PathBuf) {
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Blinker Demo/Blinker Demo.alp")
        .unwrap();
    let path = alchitry_library::create_project(
        &template.id,
        "Blinker Harness",
        template.compatible_boards[0],
        directory.0.join("project"),
    )
    .unwrap();
    (directory, path)
}

#[gpui_kit::test]
fn editor_changes_autosave_after_the_debounce_delay(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor, initial_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (file, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let panel = shell.open_file(file, window, cx).unwrap();
                (file, panel.read(cx).editor.clone())
            });
            window.render_frame(cx);
            let initial_text = editor.read(cx).text().to_string();
            (file, editor, initial_text)
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(
                Some(initial_text.len()..initial_text.len()),
                "// autosaved\n",
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(file)
                .unwrap()
                .dirty
        );
    });

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    cx.update(|cx| {
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert!(!document.dirty);
        assert_eq!(fs::read_to_string(top_path).unwrap(), document.text);
    });
}

#[gpui_kit::test]
fn clean_open_file_prompts_and_reloads_from_disk_preserving_cursor_and_updating_analysis(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor, initial_text, initial_seq) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (file, editor, initial_seq) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let panel = shell.open_file(file, window, cx).unwrap();
                let seq = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .analysis
                    .current_sequence();
                (file, panel.read(cx).editor.clone(), seq)
            });
            // Place cursor near the start so we can verify minimal edit preserves it on reload.
            editor.update(cx, |state, cx| {
                state.set_selected_range(7..7, cx);
            });
            window.render_frame(cx);
            let initial_text = editor.read(cx).text().to_string();
            (file, editor, initial_text, initial_seq)
        })
        .unwrap();

    let external_text = format!("{initial_text}\n// externally appended\n");
    fs::write(&top_path, &external_text).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("editor-external-banner-{}", file.0))
                .is_none()
        );
    })
    .unwrap();
    cx.run_until_parked();

    // Open file must not auto-reload; confirmation dialog must be open with original text intact.
    let dialog_window = cx
        .update(|cx| {
            let shell_ref = shell.read(cx);
            assert_eq!(editor.read(cx).text().to_string(), initial_text);
            assert_eq!(
                shell_ref.shared.documents.borrow().get(file).unwrap().text,
                initial_text
            );
            shell_ref.dialog_window
        })
        .expect("external-change confirmation should open for clean open file");

    // Choose "Reload from Disk".
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert_eq!(shell_ref.dialog_window, None);
        let document = shell_ref
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(document.text, external_text);
        assert!(!document.dirty);
        assert_eq!(document.external_state, ExternalFileState::InSync);
        assert_eq!(editor.read(cx).text().to_string(), external_text);
        assert_eq!(
            editor.read(cx).cursor(),
            7,
            "minimal_text_edit reload should preserve cursor offset before the appended tail"
        );
        assert_eq!(
            shell_ref.shared.status.borrow().as_str(),
            "Reloaded alchitry_top.luc from disk."
        );
        let updated_seq = shell_ref
            .shared
            .session
            .borrow()
            .as_ref()
            .unwrap()
            .analysis
            .current_sequence();
        assert!(
            updated_seq > initial_seq,
            "reloaded document should be pushed to AnalysisController"
        );
    });
}

#[gpui_kit::test]
fn clean_open_file_prompts_and_keep_editor_changes_overwrites_disk(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (file, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let panel = shell.open_file(file, window, cx).unwrap();
                (file, panel.read(cx).editor.clone())
            });
            window.render_frame(cx);
            let original_text = editor.read(cx).text().to_string();
            (file, editor, original_text)
        })
        .unwrap();

    let external_text = "module externally_updated () {}\n";
    fs::write(&top_path, external_text).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("external-change confirmation should open for clean open file");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(document.text, original_text);
        assert!(!document.dirty);
        assert_eq!(editor.read(cx).text().to_string(), original_text);
        assert_eq!(fs::read_to_string(&top_path).unwrap(), original_text);
        assert_eq!(shell.read(cx).dialog_window, None);

        // Subsequent poll sees disk matches editor and does not re-open the dialog.
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}

#[gpui_kit::test]
fn keeping_editor_changes_overwrites_external_changes_from_confirmation(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (file, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let panel = shell.open_file(file, window, cx).unwrap();
                (file, panel.read(cx).editor.clone())
            });
            window.render_frame(cx);
            let original_text = editor.read(cx).text().to_string();
            (file, editor, original_text)
        })
        .unwrap();

    let editor_text = format!("{original_text}// editor version\n");
    let external_text = "module external_version () {}\n";
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(
                Some(original_text.len()..original_text.len()),
                "// editor version\n",
                window,
                cx,
            );
        });
    })
    .unwrap();
    fs::write(&top_path, external_text).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("external-change confirmation should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(document.text, editor_text);
        assert!(!document.dirty);
        assert_eq!(document.external_state, ExternalFileState::InSync);
        assert_eq!(fs::read_to_string(&top_path).unwrap(), editor_text);
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}

#[gpui_kit::test]
fn external_change_dialog_only_prompts_for_open_files_while_reloading_closed_files(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, top_original, blinker_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let documents = shell.shared.documents.borrow();
                let top = documents
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap();
                let blinker = documents
                    .iter()
                    .find(|document| document.path == blinker_path)
                    .unwrap();
                (top.id, top.text.clone(), blinker.id)
            })
        })
        .unwrap();

    let top_editor_text = format!("{top_original}// editor keep\n");
    let top_external_text = "module external_top () {}\n";
    let blinker_external_text = "module external_blinker () {}\n";
    fs::write(&top_path, top_external_text).unwrap();
    fs::write(&blinker_path, blinker_external_text).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_file, top_editor_text.clone())
            );
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Closed file should already be reloaded even before the user responds for the open file.
    cx.update(|cx| {
        let blinker_doc = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(blinker_file)
            .unwrap()
            .clone();
        assert_eq!(blinker_doc.text, blinker_external_text);
    });

    // Keeping editor changes should only affect the open file and leave the closed file reloaded.
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("external-change confirmation should open for open file");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let documents = shell.read(cx).shared.documents.borrow();
        assert_eq!(documents.get(top_file).unwrap().text, top_editor_text);
        assert_eq!(fs::read_to_string(&top_path).unwrap(), top_editor_text);
        assert_eq!(
            documents.get(blinker_file).unwrap().text,
            blinker_external_text
        );
        assert_eq!(
            fs::read_to_string(&blinker_path).unwrap(),
            blinker_external_text
        );
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}

#[gpui_kit::test]
fn deferred_external_change_prompts_once_dialog_is_unblocked(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let top = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .clone();
                shell.open_file(top.id, window, cx);
                (top.id, top.text)
            })
        })
        .unwrap();

    let external_text = "module changed_while_blocked () {}\n";
    fs::write(&top_path, external_text).unwrap();

    // First poll runs while another modal dialog is pending: do not auto-reload or open a dialog.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.dialog_window_pending = true;
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert_eq!(shell_ref.dialog_window, None);
        let doc = shell_ref
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(doc.text, original_text);
    });

    // Once unblocked, the next check opens the confirmation dialog and allows reloading.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.dialog_window_pending = false;
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("dialog should open once modal blocker clears");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        let doc = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(doc.text, external_text);
        assert_eq!(doc.external_state, ExternalFileState::InSync);
    });
}

#[gpui_kit::test]
fn deleted_open_file_shows_banner_with_restore_from_editor_and_remove_from_project(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, top_original, blinker_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let (top_file, top_original, blinker_file) = {
                    let documents = shell.shared.documents.borrow();
                    let top = documents
                        .iter()
                        .find(|document| document.path == top_path)
                        .unwrap();
                    let blinker = documents
                        .iter()
                        .find(|document| document.path == blinker_path)
                        .unwrap();
                    (top.id, top.text.clone(), blinker.id)
                };
                shell.open_file(blinker_file, window, cx);
                shell.open_file(top_file, window, cx);
                (top_file, top_original, blinker_file)
            })
        })
        .unwrap();

    fs::remove_file(&top_path).unwrap();
    fs::remove_file(&blinker_path).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("editor-external-banner-{}", top_file.0))
                .is_some()
        );
        assert!(
            window
                .try_find(format!("editor-tab-dirty-{}", top_file.0))
                .is_none(),
            "tabs must not render a dirty dot"
        );
        assert_eq!(
            window.find(format!("project-file-{}", top_file.0)).label(),
            Some("Active missing project file")
        );
        let summary_problems = shell.read(cx).summary_panel.read(cx).problems();
        assert!(
            summary_problems
                .iter()
                .any(|p| p.file == top_file && p.message.contains("deleted on disk")),
            "missing file should appear as a problem in Project Summary"
        );
        fast_click(
            window,
            format!("editor-banner-restore-deleted-{}", top_file.0),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    // "Restore from Editor" immediately writes the buffer back to disk, dismisses the banner,
    // and clears the missing-file marker in the project tree and summary.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("editor-external-banner-{}", top_file.0))
                .is_none()
        );
        assert!(
            window
                .try_find(format!("editor-tab-dirty-{}", top_file.0))
                .is_none()
        );
        assert_eq!(fs::read_to_string(&top_path).unwrap(), top_original);
        assert_eq!(
            window.find(format!("project-file-{}", top_file.0)).label(),
            Some("Active project file")
        );
        let restored = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(top_file)
            .unwrap()
            .clone();
        assert!(!restored.dirty);
        assert_eq!(restored.external_state, ExternalFileState::InSync);
        let summary_problems = shell.read(cx).summary_panel.read(cx).problems();
        assert!(
            summary_problems
                .iter()
                .all(|p| !(p.file == top_file && p.message.contains("deleted on disk"))),
            "restored file should no longer appear as missing in Project Summary"
        );
    })
    .unwrap();

    // Switch to the other deleted tab and click "Remove from Project" on the banner.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(blinker_file, window, cx);
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("editor-external-banner-{}", blinker_file.0))
                .is_some()
        );
        fast_click(
            window,
            format!("editor-banner-close-tab-{}", blinker_file.0),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert!(
            shell_ref
                .editor_panels
                .iter()
                .all(|entry| entry.panel.read(cx).file != blinker_file),
            "Remove button on deleted banner should close the tab"
        );
        assert!(
            shell_ref
                .shared
                .documents
                .borrow()
                .get(blinker_file)
                .is_none(),
            "removing deleted file should drop it from DocumentStore"
        );
        assert!(
            shell_ref
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .files
                .iter()
                .all(|file| file.id != blinker_file),
            "removing deleted file should drop it from ProjectInfo"
        );
    });
    let alp_text = fs::read_to_string(directory.0.join("project/Blinker Harness.alp")).unwrap();
    assert!(
        !alp_text.contains("blinker.luc"),
        "removing deleted file should remove its reference from the .alp file: {alp_text}"
    );
}

#[gpui_kit::test]
fn external_project_file_change_refreshes_project_and_preserves_dirty_buffers(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let documents = shell.shared.documents.borrow();
                let top = documents
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap();
                (top.id, top.text.clone())
            })
        })
        .unwrap();

    let dirty_text = format!("{original_text}// preserved across alp reload\n");
    cx.update_window(window_handle.into(), |_, _, cx| {
        shell.update(cx, |shell, _| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_file, dirty_text.clone())
            );
        });
    })
    .unwrap();

    // Externally add a new source file and update the .alp manifest.
    let added_path = create_project_file(
        &project_path,
        "source/external_mod.luc",
        NewFileKind::Lucid,
        "module external_mod () {}\n",
    )
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        let documents = shell_ref.shared.documents.borrow();
        let added = documents
            .iter()
            .find(|document| document.path == added_path)
            .expect("external .alp change should load newly added file into project");
        assert!(!added.dirty);
        let top = documents
            .iter()
            .find(|document| document.path == top_path)
            .unwrap();
        assert!(top.dirty);
        assert_eq!(top.text, dirty_text);
        assert_eq!(
            shell_ref.shared.status.borrow().as_str(),
            "Reloaded project file from disk."
        );
    });
}

#[gpui_kit::test]
fn external_project_file_change_with_modified_open_file_still_prompts_for_open_file(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let original_text = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let top = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .clone();
                shell.open_file(top.id, window, cx);
                top.text
            })
        })
        .unwrap();

    let added_path = create_project_file(
        &project_path,
        "source/external_mod.luc",
        NewFileKind::Lucid,
        "module external_mod () {}\n",
    )
    .unwrap();
    let external_top = "module externally_modified_with_alp () {}\n";
    fs::write(&top_path, external_top).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| {
            let shell_ref = shell.read(cx);
            let documents = shell_ref.shared.documents.borrow();
            assert!(
                documents.iter().any(|document| document.path == added_path),
                "external .alp change should still load newly added file"
            );
            let top = documents
                .iter()
                .find(|document| document.path == top_path)
                .unwrap();
            assert_eq!(
                top.text, original_text,
                "open file should not be silently reloaded during .alp refresh"
            );
            shell_ref.dialog_window
        })
        .expect("confirmation dialog should open for modified open file after .alp refresh");

    // Reload from disk via confirmation dialog.
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert_eq!(shell_ref.dialog_window, None);
        let top = shell_ref
            .shared
            .documents
            .borrow()
            .iter()
            .find(|document| document.path == top_path)
            .unwrap()
            .clone();
        assert_eq!(top.text, external_top);
        assert!(!top.dirty);
    });
}

#[gpui_kit::test]
fn closed_files_reload_from_disk_without_showing_confirmation_dialog(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, blinker_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let documents = shell.shared.documents.borrow();
                let top_file = documents
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let blinker_file = documents
                    .iter()
                    .find(|document| document.path == blinker_path)
                    .unwrap()
                    .id;
                (top_file, blinker_file)
            })
        })
        .unwrap();

    // Modify a file that was never opened in an editor tab.
    let updated_blinker = "module blinker () {}\n";
    fs::write(&blinker_path, updated_blinker).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(blinker_file)
            .unwrap()
            .clone();
        assert_eq!(document.text, updated_blinker);
        assert!(!document.dirty);
    });

    // Close the initially opened file, then modify it on disk as well.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            let panel_id = shell
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == top_file)
                .unwrap()
                .panel
                .entity_id();
            shell.close_editor_panel(panel_id, window, cx);
        });
    })
    .unwrap();
    let updated_top = "module closed_top_reloaded () {}\n";
    fs::write(&top_path, updated_top).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(top_file)
            .unwrap()
            .clone();
        assert_eq!(document.text, updated_top);
        assert!(!document.dirty);
    });
}

#[gpui_kit::test]
fn opening_a_closed_file_reloads_pending_external_changes_without_prompting(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let blinker_file = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == blinker_path)
                    .unwrap()
                    .id
            })
        })
        .unwrap();

    let external_text = "module fresh_on_open () {}\n";
    fs::write(&blinker_path, external_text).unwrap();

    let editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.activate_window();
            shell.update(cx, |shell, cx| {
                let panel = shell.open_file(blinker_file, window, cx).unwrap();
                shell.check_external_file_changes(window, cx);
                panel.read(cx).editor.clone()
            })
        })
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(editor.read(cx).text().to_string(), external_text);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(blinker_file)
                .unwrap()
                .text,
            external_text
        );
    });
}

#[gpui_kit::test]
fn closed_deleted_files_are_marked_missing_and_can_be_opened_to_restore_or_prompt_on_close(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, blinker_file, blinker_original) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let documents = shell.shared.documents.borrow();
                let top_file = documents
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let blinker = documents
                    .iter()
                    .find(|document| document.path == blinker_path)
                    .unwrap();
                (top_file, blinker.id, blinker.text.clone())
            })
        })
        .unwrap();

    // 1. Delete an unopened file externally and poll -> kept in project, marked DeletedOnDisk,
    // flagged as missing in ProjectPanel and ProjectSummaryPanel.
    fs::remove_file(&blinker_path).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
        assert_eq!(
            window
                .find(format!("project-file-{}", blinker_file.0))
                .label(),
            Some("Missing project file")
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert_eq!(shell_ref.dialog_window, None);
        let doc = shell_ref
            .shared
            .documents
            .borrow()
            .get(blinker_file)
            .expect("closed deleted file should stay in DocumentStore so user can inspect/restore")
            .clone();
        assert_eq!(doc.external_state, ExternalFileState::DeletedOnDisk);
        assert_eq!(doc.text, blinker_original);
        assert!(
            shell_ref
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .files
                .iter()
                .any(|file| file.id == blinker_file),
            "closed deleted file should remain in ProjectInfo until user removes it"
        );
        assert!(
            shell_ref.shared.documents.borrow().get(top_file).is_some(),
            "open file must remain unaffected"
        );
        let summary_problems = shell_ref.summary_panel.read(cx).problems();
        assert!(
            summary_problems
                .iter()
                .any(|p| p.file == blinker_file && p.message.contains("deleted on disk")),
            "closed missing file should appear in Project Summary problems"
        );
    });
    let alp_text = fs::read_to_string(&project_path).unwrap();
    assert!(
        alp_text.contains("blinker.luc"),
        "closed deleted file should remain in .alp until user chooses to remove it: {alp_text}"
    );

    // 2. Opening the closed missing file opens it in the editor with the deleted-file banner.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            assert!(
                shell.open_file(blinker_file, window, cx).is_some(),
                "user should be able to open a closed missing file to see what happened"
            );
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("editor-external-banner-{}", blinker_file.0))
                .is_some(),
            "opening a missing file should display the deleted-on-disk banner"
        );
        // Restore it from the editor banner.
        window.click(
            format!("editor-banner-restore-deleted-{}", blinker_file.0),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read_to_string(&blinker_path).unwrap(), blinker_original);

    // 3. Create another closed file, delete it externally (keep it CLOSED!), and try closing the window ->
    // triggers the missing-file dialog even though the file is not open in any tab.
    let (extra_file, extra_path, extra_original) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell
                    .create_named_project_file(NewFileKind::Lucid, "extra.luc", window, cx)
                    .unwrap();
                let extra_path = directory.0.join("project/source/extra.luc");
                let (extra_file, extra_original) = {
                    let docs = shell.shared.documents.borrow();
                    let doc = docs.iter().find(|doc| doc.path == extra_path).unwrap();
                    (doc.id, doc.text.clone())
                };
                let panel_id = shell
                    .editor_panels
                    .iter()
                    .find(|entry| entry.panel.read(cx).file == extra_file)
                    .unwrap()
                    .panel
                    .entity_id();
                shell.close_editor_panel(panel_id, window, cx);
                (extra_file, extra_path, extra_original)
            })
        })
        .unwrap();
    fs::remove_file(&extra_path).unwrap();

    // Request window close without opening extra.luc -> prompts about the missing file!
    let closed_immediately = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.request_close(window, cx))
        })
        .unwrap();
    assert!(
        !closed_immediately,
        "closing window with a closed missing file must not close without prompting"
    );
    cx.run_until_parked();

    // Cancel aborts window close and keeps extra.luc marked missing.
    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("window close should open missing-file dialog for closed deleted file");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(cx.update_window(window_handle.into(), |_, _, _| ()).is_ok());
    assert!(!extra_path.exists());
    cx.update(|cx| {
        assert_eq!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(extra_file)
                .unwrap()
                .external_state,
            ExternalFileState::DeletedOnDisk
        );
    });

    // Request window close again and choose "Restore from Editor" -> restores extra.luc and closes window.
    let closed_immediately = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.request_close(window, cx))
        })
        .unwrap();
    assert!(!closed_immediately);
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("window close should prompt again for closed deleted file");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-primary", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(fs::read_to_string(&extra_path).unwrap(), extra_original);
    assert!(
        cx.update_window(window_handle.into(), |_, _, _| ())
            .is_err(),
        "window should close once the missing closed file is restored"
    );
}

#[gpui_kit::test]
fn closing_deleted_open_tab_prompts_to_restore_remove_or_cancel(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, top_panel_id, top_original, blinker_file, blinker_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let (top_file, top_original, blinker_file) = {
                    let documents = shell.shared.documents.borrow();
                    let top = documents.iter().find(|doc| doc.path == top_path).unwrap();
                    let blinker = documents
                        .iter()
                        .find(|doc| doc.path == blinker_path)
                        .unwrap();
                    (top.id, top.text.clone(), blinker.id)
                };
                let blinker_panel = shell.open_file(blinker_file, window, cx).unwrap();
                let top_panel = shell.open_file(top_file, window, cx).unwrap();
                (
                    top_file,
                    top_panel.entity_id(),
                    top_original,
                    blinker_file,
                    blinker_panel.entity_id(),
                )
            })
        })
        .unwrap();

    fs::remove_file(&top_path).unwrap();
    fs::remove_file(&blinker_path).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();

    // 1. Try to close DeletedOnDisk tab -> Cancel keeps it open and still deleted.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(top_panel_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("closing DeletedOnDisk tab should prompt Restore from Editor / Remove / Cancel");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.viewport_size();
        assert!(
            window.find("choice-cancel").bounds().origin.x >= gpui_kit::px(0.),
            "Cancel button must not be clipped off the left edge"
        );
        assert!(
            window.find("choice-primary").bounds().right() <= viewport.width,
            "Primary button must not be clipped off the right edge"
        );
        fast_click(window, "choice-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert_eq!(shell_ref.dialog_window, None);
        assert!(
            shell_ref
                .editor_panels
                .iter()
                .any(|entry| entry.panel.entity_id() == top_panel_id),
            "Cancel should keep the deleted tab open"
        );
        let doc = shell_ref
            .shared
            .documents
            .borrow()
            .get(top_file)
            .unwrap()
            .clone();
        assert_eq!(doc.external_state, ExternalFileState::DeletedOnDisk);
    });
    assert!(!top_path.exists());

    // 2. Try to close DeletedOnDisk tab again -> Restore from Editor recreates file on disk and closes tab.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(top_panel_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("closing DeletedOnDisk tab should reopen prompt");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-primary", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(fs::read_to_string(&top_path).unwrap(), top_original);
    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert!(
            shell_ref
                .editor_panels
                .iter()
                .all(|entry| entry.panel.entity_id() != top_panel_id),
            "Restore should close the tab"
        );
        let doc = shell_ref
            .shared
            .documents
            .borrow()
            .get(top_file)
            .unwrap()
            .clone();
        assert!(!doc.dirty);
        assert_eq!(doc.external_state, ExternalFileState::InSync);
    });

    // 3. Try to close DeletedOnDisk tab -> Remove closes tab and removes file from project & .alp.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(blinker_panel_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("closing DeletedOnDisk tab should prompt Restore from Editor / Remove / Cancel");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-secondary", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!blinker_path.exists());
    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert!(
            shell_ref
                .editor_panels
                .iter()
                .all(|entry| entry.panel.entity_id() != blinker_panel_id)
        );
        assert!(
            shell_ref
                .shared
                .documents
                .borrow()
                .get(blinker_file)
                .is_none()
        );
    });
    let alp_text = fs::read_to_string(&project_path).unwrap();
    assert!(!alp_text.contains("blinker.luc"));
}

#[gpui_kit::test]
fn closing_open_tab_with_unresolved_external_modification_prompts_keep_reload_or_cancel(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let (top_file, top_panel_id, top_original, blinker_file, blinker_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let (top_file, top_original, blinker_file) = {
                    let documents = shell.shared.documents.borrow();
                    let top = documents.iter().find(|doc| doc.path == top_path).unwrap();
                    let blinker = documents
                        .iter()
                        .find(|doc| doc.path == blinker_path)
                        .unwrap();
                    (top.id, top.text.clone(), blinker.id)
                };
                let blinker_panel = shell.open_file(blinker_file, window, cx).unwrap();
                let top_panel = shell.open_file(top_file, window, cx).unwrap();
                (
                    top_file,
                    top_panel.entity_id(),
                    top_original,
                    blinker_file,
                    blinker_panel.entity_id(),
                )
            })
        })
        .unwrap();

    // 1. Modify top_path externally, open the background dialog, and DISMISS it without choosing.
    let top_external = "module external_top_dismissed () {}\n";
    fs::write(&top_path, top_external).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let bg_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("background external-change dialog should open");
    cx.update_window(bg_dialog, |_, window, _| {
        window.remove_window();
    })
    .unwrap();
    cx.run_until_parked();

    // Dismissing must NOT overwrite disk or reload; file remains ModifiedOnDisk and does not spam polls.
    assert_eq!(fs::read_to_string(&top_path).unwrap(), top_external);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("editor-tab-dirty-{}", top_file.0))
                .is_none()
        );
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert_eq!(
            shell_ref.dialog_window, None,
            "dismissed external change should not immediately re-open background dialog"
        );
        let doc = shell_ref
            .shared
            .documents
            .borrow()
            .get(top_file)
            .unwrap()
            .clone();
        assert_eq!(doc.text, top_original);
        assert_eq!(doc.external_state, ExternalFileState::ModifiedOnDisk);
    });

    // Closing the dismissed ModifiedOnDisk tab must prompt -> Cancel keeps it open.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(top_panel_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let close_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("closing unresolved modified tab should prompt");
    cx.update_window(close_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .any(|entry| entry.panel.entity_id() == top_panel_id)
        );
    });

    // Closing again and choosing "Keep Editor Changes" overwrites disk and closes tab.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(top_panel_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let close_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("closing unresolved modified tab should prompt again");
    cx.update_window(close_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-primary", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(fs::read_to_string(&top_path).unwrap(), top_original);
    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert!(
            shell_ref
                .editor_panels
                .iter()
                .all(|entry| entry.panel.entity_id() != top_panel_id)
        );
        assert_eq!(
            shell_ref
                .shared
                .documents
                .borrow()
                .get(top_file)
                .unwrap()
                .external_state,
            ExternalFileState::InSync
        );
    });

    // 2. Modify blinker_path externally WITHOUT polling first, then immediately close its tab -> prompts!
    let blinker_external = "module external_blinker_before_poll () {}\n";
    fs::write(&blinker_path, blinker_external).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(blinker_panel_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let close_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("closing a tab modified on disk before poll should prompt");
    cx.update_window(close_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-secondary", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shell_ref = shell.read(cx);
        assert!(
            shell_ref
                .editor_panels
                .iter()
                .all(|entry| entry.panel.entity_id() != blinker_panel_id)
        );
        let doc = shell_ref
            .shared
            .documents
            .borrow()
            .get(blinker_file)
            .unwrap()
            .clone();
        assert_eq!(doc.text, blinker_external);
        assert!(!doc.dirty);
        assert_eq!(doc.external_state, ExternalFileState::InSync);
    });
}

#[gpui_kit::test]
fn closing_window_prompts_for_deleted_and_modified_files_in_sequence(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = blinker_project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let blinker_path = directory.0.join("project/source/blinker.luc");
    let (window_handle, shell) = workspace(cx);
    let blinker_original = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let (top_file, blinker_file, blinker_original) = {
                    let documents = shell.shared.documents.borrow();
                    let top = documents.iter().find(|doc| doc.path == top_path).unwrap();
                    let blinker = documents
                        .iter()
                        .find(|doc| doc.path == blinker_path)
                        .unwrap();
                    (top.id, blinker.id, blinker.text.clone())
                };
                shell.open_file(blinker_file, window, cx);
                shell.open_file(top_file, window, cx);
                blinker_original
            })
        })
        .unwrap();

    // Delete top_path while modifying blinker_path on disk.
    fs::remove_file(&top_path).unwrap();
    fs::write(&blinker_path, "module modified_blinker_on_disk () {}\n").unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_file_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Dismiss the background external-change dialog for blinker.luc without reloading or overwriting.
    if let Some(bg_dialog) = cx.update(|cx| shell.read(cx).dialog_window) {
        cx.update_window(bg_dialog, |_, window, _| {
            window.remove_window();
        })
        .unwrap();
        cx.run_until_parked();
    }

    // 1. Request window close -> returns false and prompts for deleted file; Cancel aborts close.
    let closed_immediately = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.request_close(window, cx))
        })
        .unwrap();
    assert!(!closed_immediately);
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("window close should prompt for deleted file");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Main window is still open after Cancel.
    assert!(cx.update_window(window_handle.into(), |_, _, _| ()).is_ok());

    // 2. Request window close again -> Remove deleted file, then Keep Editor Changes for modified file -> window closes!
    let closed_immediately = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| shell.request_close(window, cx))
        })
        .unwrap();
    assert!(!closed_immediately);
    cx.run_until_parked();

    let deleted_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("window close should prompt for deleted file");
    cx.update_window(deleted_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-secondary", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let modified_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("window close should chain to modified open file prompt");
    cx.update_window(modified_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "choice-primary", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Deleted file was removed from .alp, modified file was overwritten with editor text, and window closed!
    let alp_text = fs::read_to_string(&project_path).unwrap();
    assert!(
        !alp_text.contains("alchitry_top.luc"),
        "removed deleted file should be removed from .alp on window close: {alp_text}"
    );
    assert_eq!(fs::read_to_string(&blinker_path).unwrap(), blinker_original);
    assert!(
        cx.update_window(window_handle.into(), |_, _, _| ())
            .is_err(),
        "main window should close once all conflicts are resolved"
    );
}

#[gpui_kit::test]
fn editing_read_only_component_offers_local_copy_and_replaces_read_only_version(
    cx: &mut TestAppContext,
) {
    let (directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (component_id, component_text, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (component_id, component_text, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let doc = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| {
                        doc.role == FileRole::Library
                            && doc
                                .path
                                .to_string_lossy()
                                .ends_with("reset_conditioner.luc")
                    })
                    .cloned()
                    .expect("base project should include reset_conditioner.luc component");
                let panel = shell.open_file(doc.id, window, cx).unwrap();
                (doc.id, doc.text, panel.read(cx).editor.clone())
            });
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            (component_id, component_text, editor)
        })
        .unwrap();

    // Non-editing navigation and Find bar typing must not pop up the read-only dialog.
    let find_shortcut = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    cx.update_window(window_handle.into(), |_, window, cx| {
        fast_press(window, "right", cx);
        fast_press(window, find_shortcut, cx);
        fast_input(window, "reset", cx);
        fast_press(window, "escape", cx);
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(editor.read(cx).text().to_string(), component_text);
    });

    // Typing into the read-only component opens the read-only dialog offering a local copy.
    cx.update_window(window_handle.into(), |_, window, cx| {
        fast_input(window, "x", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("read-only dialog should open when typing in a component");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-message").is_some());
        assert!(window.try_find("confirmation-cancel").is_some());
        assert!(window.try_find("confirmation-confirm").is_some());
        assert!(window.try_find_by_label("Make Local Copy").is_some());
        fast_click(window, "confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let local_copy_path = directory.0.join("project/source/reset_conditioner.luc");
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(!local_copy_path.exists());
        let doc = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(component_id)
            .unwrap()
            .clone();
        assert!(doc.read_only);
        assert_eq!(doc.text, component_text);
    });

    // Pressing Backspace also opens the read-only dialog; confirming creates a local copy and
    // removes the read-only component so only one editable copy exists.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        fast_press(window, "backspace", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("read-only dialog should open on Backspace");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(local_copy_path.is_file());
    assert_eq!(
        fs::read_to_string(&local_copy_path).unwrap(),
        component_text
    );

    let new_editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let editor = {
                let shell_read = shell.read(cx);
                assert_eq!(shell_read.dialog_window, None);
                let documents = shell_read.shared.documents.borrow();
                let matching: Vec<_> = documents
                    .iter()
                    .filter(|doc| {
                        doc.path
                            .to_string_lossy()
                            .ends_with("reset_conditioner.luc")
                    })
                    .cloned()
                    .collect();
                assert_eq!(
                    matching.len(),
                    1,
                    "read-only component should be removed so only one copy exists"
                );
                assert!(!matching[0].read_only);
                assert_eq!(matching[0].role, FileRole::Source);
                assert_eq!(
                    *shell_read.shared.active_file.borrow(),
                    Some(matching[0].id)
                );
                let active_panel = shell_read
                    .editor_panels
                    .iter()
                    .find(|entry| entry.panel.read(cx).file == matching[0].id)
                    .expect("new local copy should be open in an editor tab")
                    .panel
                    .clone();
                active_panel.read(cx).editor.clone()
            };
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            fast_input(window, "//", cx);
            editor
        })
        .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(new_editor.read(cx).text().to_string().starts_with("//"));
    });

    let alp: serde_json::Value = serde_json::from_slice(&fs::read(&project_path).unwrap()).unwrap();
    let source_files = alp["project"]["sourceFiles"].as_array().unwrap();
    assert!(!source_files.iter().any(|entry| {
        entry["file"]["type"] == "Component"
            && entry["file"]["path"]
                .as_str()
                .is_some_and(|p| p.ends_with("reset_conditioner.luc"))
    }));
    assert!(source_files.iter().any(|entry| {
        entry["file"]["type"] == "DiskFile"
            && entry["file"]["path"] == "source/reset_conditioner.luc"
    }));
}

#[gpui_kit::test]
fn editing_read_only_constraint_component_creates_local_constraint_copy(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (component_text, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (component_text, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let doc = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| {
                        doc.role == FileRole::Library
                            && doc.path.to_string_lossy().ends_with("alchitry.acf")
                    })
                    .cloned()
                    .expect("base project should include alchitry.acf constraint component");
                let panel = shell.open_file(doc.id, window, cx).unwrap();
                (doc.text, panel.read(cx).editor.clone())
            });
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            (component_text, editor)
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        fast_press(window, "enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("read-only dialog should open on Enter in constraint component");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-cancel").is_some());
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let local_acf = directory.0.join("project/constraint/alchitry.acf");
    assert!(local_acf.is_file());
    assert_eq!(fs::read_to_string(&local_acf).unwrap(), component_text);

    cx.update(|cx| {
        assert_eq!(editor.read(cx).text().to_string(), component_text);
        let documents = shell.read(cx).shared.documents.borrow();
        let matching: Vec<_> = documents
            .iter()
            .filter(|doc| doc.path.to_string_lossy().ends_with("alchitry.acf"))
            .cloned()
            .collect();
        assert_eq!(matching.len(), 1);
        assert!(!matching[0].read_only);
        assert_eq!(matching[0].role, FileRole::Source);
    });
}

#[gpui_kit::test]
fn editing_non_component_read_only_file_shows_info_dialog_without_copy_offer(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let project_dir = project_path.parent().unwrap().to_path_buf();
    let stub_text = "module clk_wiz_0(input clk_in1, output clk_out1); endmodule\n";
    fs::create_dir_all(project_dir.join("cores/clk_wiz_0")).unwrap();
    fs::write(
        project_dir.join("cores/clk_wiz_0/clk_wiz_0_stub.v"),
        stub_text,
    )
    .unwrap();
    fs::write(
        project_dir.join("cores/clk_wiz_0/clk_wiz_0.xci"),
        r#"{"ip_inst":{"project_parameters":{"PART":[{"value":"xc7a35tftg256-1"}]}}}"#,
    )
    .unwrap();
    let mut alp: serde_json::Value =
        serde_json::from_slice(&fs::read(&project_path).unwrap()).unwrap();
    alp["project"]["ipCores"] = serde_json::json!([
        {
            "name": "clk_wiz_0",
            "stub": { "type": "DiskFile", "path": "cores/clk_wiz_0/clk_wiz_0_stub.v" },
            "files": [
                { "type": "DiskFile", "path": "cores/clk_wiz_0/clk_wiz_0.xci" }
            ]
        }
    ]);
    fs::write(&project_path, serde_json::to_vec_pretty(&alp).unwrap()).unwrap();

    let (window_handle, shell) = workspace(cx);
    let (stub_id, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (stub_id, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let doc = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| doc.role == FileRole::IpStub)
                    .cloned()
                    .expect("project should include read-only IP stub");
                assert!(doc.read_only);
                let panel = shell.open_file(doc.id, window, cx).unwrap();
                (doc.id, panel.read(cx).editor.clone())
            });
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            (stub_id, editor)
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        fast_input(window, "a", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("read-only info dialog should open when typing in an IP stub");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-message").is_some());
        assert!(
            window.try_find("confirmation-cancel").is_none(),
            "non-component read-only dialog should not offer to make a local copy"
        );
        assert!(window.try_find("confirmation-confirm").is_some());
        assert!(window.try_find_by_label("OK").is_some());
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(editor.read(cx).text().to_string(), stub_text);
        let doc = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(stub_id)
            .unwrap()
            .clone();
        assert!(doc.read_only);
        assert_eq!(doc.text, stub_text);
    });
}

#[gpui_kit::test]
fn read_only_component_copy_reports_error_when_target_file_already_exists(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let existing_local = directory.0.join("project/source/reset_conditioner.luc");
    fs::write(&existing_local, "// pre-existing untracked file\n").unwrap();

    let (window_handle, shell) = workspace(cx);
    let component_id = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (component_id, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let doc = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| {
                        doc.role == FileRole::Library
                            && doc
                                .path
                                .to_string_lossy()
                                .ends_with("reset_conditioner.luc")
                    })
                    .cloned()
                    .expect("base project should include reset_conditioner.luc component");
                let panel = shell.open_file(doc.id, window, cx).unwrap();
                (doc.id, panel.read(cx).editor.clone())
            });
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            shell.update(cx, |shell, cx| {
                shell.format_active_editor(window, cx);
            });
            component_id
        })
        .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("format on read-only component should open read-only dialog");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Pre-existing file is preserved, read-only component remains, and an error dialog is shown.
    assert_eq!(
        fs::read_to_string(&existing_local).unwrap(),
        "// pre-existing untracked file\n"
    );
    let error_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("collision error dialog should open");
    cx.update_window(error_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-cancel").is_none());
        assert!(window.try_find_by_label("OK").is_some());
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        let doc = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(component_id)
            .unwrap()
            .clone();
        assert!(doc.read_only);
    });
}
