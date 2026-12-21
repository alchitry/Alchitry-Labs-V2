use std::{fs, path::PathBuf};

use alchitry_library::list_templates;
use gpui_kit::{AppContext, EntityInputHandler, TestAppContext, test::TestWindowExt};

use crate::services::project::ProjectSession;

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
        )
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
fn reloading_external_changes_updates_open_editor_text(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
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
            })
        })
        .unwrap();
    let external_text = "module externally_updated () {}\n";
    fs::write(&top_path, external_text).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("external-change confirmation should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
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
        assert_eq!(document.text, external_text);
        assert!(!document.dirty);
        assert_eq!(editor.read(cx).text().to_string(), external_text);
        assert_eq!(fs::read_to_string(top_path).unwrap(), external_text);
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}

#[gpui_kit::test]
fn keeping_editor_changes_overwrites_external_changes_from_confirmation(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let documents = shell.shared.documents.borrow();
                let document = documents
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap();
                (document.id, document.text.clone())
            })
        })
        .unwrap();
    let editor_text = format!("{original_text}// editor version\n");
    let external_text = "module external_version () {}\n";
    fs::write(&top_path, external_text).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(file, editor_text.clone())
            );
            shell.check_external_changes(window, cx);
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
        assert_eq!(fs::read_to_string(top_path).unwrap(), editor_text);
        assert_eq!(shell.read(cx).dialog_window, None);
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
            shell.check_external_changes(window, cx);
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
            shell.check_external_changes(window, cx);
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
            shell.check_external_changes(window, cx);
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
                shell.check_external_changes(window, cx);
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
