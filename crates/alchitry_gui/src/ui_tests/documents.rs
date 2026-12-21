use std::fs;

use gpui_kit::{AppContext, EntityInputHandler, TestAppContext, test::TestWindowExt};

use super::support::{open_project_for_ui_test, project, workspace};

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
        assert_eq!(document.text, editor_text);
        assert!(!document.dirty);
        assert_eq!(fs::read_to_string(top_path).unwrap(), editor_text);
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}
