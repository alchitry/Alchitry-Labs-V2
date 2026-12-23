use std::{fs, path::PathBuf};

use alchitry_boards::Board;
use alchitry_library::list_templates;
use alchitry_project::{FileRole, set_project_board};
use gpui_kit::{
    AppContext, EntityInputHandler, Focusable, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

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

#[gpui_kit::test]
fn editing_read_only_component_offers_local_copy_and_replaces_read_only_version(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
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
        window.press("right", cx);
        window.press(find_shortcut, cx);
        window.input("reset", cx);
        window.press("escape", cx);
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
        window.input("x", cx);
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
        window.click("confirmation-cancel", cx);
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
        window.press("backspace", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("read-only dialog should open on Backspace");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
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
            window.input("//", cx);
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
    cx.executor().allow_parking();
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
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("read-only dialog should open on Enter in constraint component");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-cancel").is_some());
        window.click("confirmation-confirm", cx);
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
    cx.executor().allow_parking();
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
        window.input("a", cx);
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
        window.click("confirmation-confirm", cx);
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
    cx.executor().allow_parking();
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
        window.click("confirmation-confirm", cx);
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
        window.click("confirmation-confirm", cx);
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
