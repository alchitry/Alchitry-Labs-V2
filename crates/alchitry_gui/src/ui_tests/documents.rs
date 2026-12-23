use std::{fs, path::PathBuf};

use alchitry_library::list_templates;
use alchitry_project::{NewFileKind, create_project_file};
use gpui_kit::{AppContext, EntityInputHandler, TestAppContext, test::TestWindowExt};

use crate::services::{document::ExternalFileState, project::ProjectSession};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn blinker_project() -> (TestDirectory, PathBuf) {
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Blinker Demo/Blinker Demo.alp")
        .unwrap();
    let session = ProjectSession::create(
        &template,
        "Blinker Harness",
        template.compatible_boards[0],
        directory.0.join("project"),
    )
    .unwrap();
    (directory, session.info.path.clone())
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
        window.click("confirmation-cancel", cx);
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
        window.click("confirmation-confirm", cx);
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
        window.click("confirmation-confirm", cx);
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
        window.click("confirmation-confirm", cx);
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
        window.click("confirmation-cancel", cx);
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
fn deleted_open_file_shows_banner_with_keep_in_editor_and_close_tab(cx: &mut TestAppContext) {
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
        window.click(format!("editor-banner-keep-deleted-{}", top_file.0), cx);
    })
    .unwrap();
    cx.run_until_parked();

    // "Keep in Editor" dismisses warning, marks dirty, survives subsequent poll, and recreates on save.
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
        shell.update(cx, |shell, cx| {
            shell.save_all(window, cx);
        });
        window.render_frame(cx);
        assert_eq!(fs::read_to_string(&top_path).unwrap(), top_original);
    })
    .unwrap();

    // Switch to the other deleted tab and click "Close Tab".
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
        window.click(format!("editor-banner-close-tab-{}", blinker_file.0), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .all(|entry| entry.panel.read(cx).file != blinker_file),
            "Close Tab button on deleted banner should close the tab"
        );
    });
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
        window.click("confirmation-cancel", cx);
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
