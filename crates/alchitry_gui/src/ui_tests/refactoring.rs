use std::{fs, time::Duration};

use alchitry_diagnostics::FileId;
use gpui_kit::{
    AppContext, Entity, Focusable, TestAppContext, WindowHandle,
    base::Root,
    component::input::EditorState,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::EditorTabPanel,
    services::settings::KeymapPreset,
    workspace::{WorkspaceShell, shortcuts::apply_keybindings},
};

use super::support::{TestDirectory, open_project_for_ui_test, workspace};

const CHILD_SOURCE: &str = "module child (\n    input din,\n    output dout\n) {\n    always {\n        dout = din\n    }\n}\n";

const TOP_SOURCE: &str = "module alchitry_top (\n    input clk,\n    output led[8]\n) {\n    sig my_sig[8]\n    child inst (.din(clk))\n    reset_conditioner reset_cond (.clk(clk))\n    always {\n        my_sig = 8b0\n        led = my_sig + inst.dout\n    }\n}\n";

struct RefactoringProjectFixture {
    directory: TestDirectory,
    window_handle: WindowHandle<Root>,
    shell: Entity<WorkspaceShell>,
    top_file: FileId,
    child_file: FileId,
    top_panel: Entity<EditorTabPanel>,
    top_editor: Entity<EditorState>,
}

fn open_refactoring_project(cx: &mut TestAppContext) -> RefactoringProjectFixture {
    let directory = TestDirectory::new();
    let source_dir = directory.0.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("alchitry_top.luc"), TOP_SOURCE).unwrap();
    fs::write(source_dir.join("child.luc"), CHILD_SOURCE).unwrap();
    let alp_path = directory.0.join("RefactorProj.alp");
    fs::write(
        &alp_path,
        serde_json::json!({
            "project": {
                "type": "V1.3",
                "board": "Alchitry Au",
                "projectName": "RefactorProj",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
                    { "file": { "type": "DiskFile", "path": "source/child.luc" }, "top": false },
                    { "file": { "type": "Component", "path": "Conditioning/reset_conditioner.luc" }, "top": false }
                ],
                "constraintFiles": []
            }
        })
        .to_string(),
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (top_file, child_file, top_panel, top_editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path, window, cx);
            });
            window.render_frame(cx);
            let docs = shell.read(cx).shared.documents.borrow();
            let top = docs
                .iter()
                .find(|doc| doc.path.ends_with("alchitry_top.luc"))
                .unwrap()
                .id;
            let child = docs
                .iter()
                .find(|doc| doc.path.ends_with("child.luc"))
                .unwrap()
                .id;
            let panel = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == top)
                .unwrap()
                .panel
                .clone();
            let editor = panel.read(cx).editor.clone();
            (top, child, panel, editor)
        })
        .unwrap();

    RefactoringProjectFixture {
        directory,
        window_handle,
        shell,
        top_file,
        child_file,
        top_panel,
        top_editor,
    }
}

#[gpui_kit::test]
fn find_references_groups_by_file_and_navigates_on_click_and_keyboard(cx: &mut TestAppContext) {
    let fixture = open_refactoring_project(cx);
    let dout_offset = TOP_SOURCE.find("inst.dout").unwrap() + "inst.".len() + 1;

    // Trigger Find All References via JetBrains `alt-f7`.
    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.focus(&fixture.top_editor.focus_handle(cx), cx);
        fixture.top_editor.update(cx, |state, cx| {
            state.set_selected_range(dout_offset..dout_offset, cx);
        });
        window.render_frame(cx);
        window.press("alt-f7", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("references-overlay").is_some());
        assert!(window.try_find(("references-file-group", 0usize)).is_some());
        assert!(window.try_find(("references-file-group", 1usize)).is_some());

        let overlay = fixture.shell.read(cx).references_overlay.as_ref().unwrap();
        assert_eq!(overlay.symbol_name, "dout");
        assert_eq!(overlay.references.len(), 3);
        let child_decl_idx = overlay
            .references
            .iter()
            .position(|r| r.file == fixture.child_file && r.decl)
            .expect("should include declaration in child.luc");
        assert!(
            window
                .try_find(("reference-item", child_decl_idx))
                .is_some()
        );

        // Click the declaration entry in closed `child.luc` to jump directly there.
        window.click(("reference-item", child_decl_idx), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert!(fixture.shell.read(cx).references_overlay.is_none());
        assert_eq!(
            *fixture.shell.read(cx).shared.active_file.borrow(),
            Some(fixture.child_file)
        );
        let child_panel = fixture
            .shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == fixture.child_file)
            .expect("child.luc tab should have opened")
            .panel
            .clone();
        let selected = child_panel.read(cx).editor.read(cx).selected_range();
        assert_eq!(&CHILD_SOURCE[selected], "dout");
    });

    // Re-open references in child.luc and verify keyboard navigation + Escape dismissal.
    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.press("alt-f7", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let before_idx = fixture
            .shell
            .read(cx)
            .references_overlay
            .as_ref()
            .unwrap()
            .selected_index;
        window.press("down", cx);
        window.render_frame(cx);
        let after_idx = fixture
            .shell
            .read(cx)
            .references_overlay
            .as_ref()
            .unwrap()
            .selected_index;
        assert_ne!(before_idx, after_idx);

        window.press("escape", cx);
        window.render_frame(cx);
        assert!(fixture.shell.read(cx).references_overlay.is_none());
        assert!(window.try_find("references-overlay").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn vscode_preset_shortcuts_and_context_menu_expose_rename_and_find_references(
    cx: &mut TestAppContext,
) {
    let fixture = open_refactoring_project(cx);
    let my_sig_offset = TOP_SOURCE.find("my_sig = 8b0").unwrap() + 2;

    // Switch to VS Code preset and test `f2` (Rename) and `shift-f12` (Find References).
    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        apply_keybindings(KeymapPreset::VsCode, &Default::default(), cx);
        window.focus(&fixture.top_editor.focus_handle(cx), cx);
        fixture.top_editor.update(cx, |state, cx| {
            state.set_selected_range(my_sig_offset..my_sig_offset, cx);
        });
        window.render_frame(cx);
        window.press("f2", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Dismiss upstream's inline Rename Symbol popover with Escape and trigger `shift-f12`.
    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(fixture.top_panel.read(cx).rename_session().is_some());
        assert!(window.try_find("rename-symbol-popover").is_some());

        window.press("escape", cx);
        window.render_frame(cx);
        assert!(fixture.top_panel.read(cx).rename_session().is_none());

        window.press("shift-f12", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            fixture
                .shell
                .read(cx)
                .references_overlay
                .as_ref()
                .unwrap()
                .symbol_name,
            "my_sig"
        );
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();

    // Right-click in the editor on `my_sig` and confirm context menu exposes both actions.
    let symbol_point = cx
        .update_window(fixture.window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let range = my_sig_offset..(my_sig_offset + 1);
            fixture
                .top_editor
                .read(cx)
                .range_to_bounds(&range)
                .expect("symbol bounds should be visible")
                .center()
        })
        .unwrap();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        use gpui_kit::{MouseButton, test::TestEventExt};

        cx.update_window(fixture.window_handle.into(), |_, window, cx| {
            window.pointer_move(symbol_point, None, cx);
            window.pointer_down(symbol_point, MouseButton::Right, cx);
            window.pointer_up(symbol_point, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(fixture.window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Rename Symbol…").is_some());
            let find_refs = window.find_by_label("Find All References");
            window.click(find_refs.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(fixture.window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                fixture
                    .shell
                    .read(cx)
                    .references_overlay
                    .as_ref()
                    .expect("clicking Find All References should open overlay")
                    .symbol_name,
                "my_sig"
            );
            window.press("escape", cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = symbol_point;
    }
}

#[gpui_kit::test]
fn cross_file_rename_updates_open_and_closed_files_and_triggers_autosave(cx: &mut TestAppContext) {
    let fixture = open_refactoring_project(cx);
    let dout_offset = TOP_SOURCE.find("inst.dout").unwrap() + "inst.".len() + 1;

    // Verify child.luc starts closed.
    cx.update(|cx| {
        assert!(
            fixture
                .shell
                .read(cx)
                .editor_panels
                .iter()
                .all(|entry| entry.panel.read(cx).file != fixture.child_file),
            "child.luc should start closed to verify closed-file rename"
        );
    });

    // Focus top editor, place cursor on `dout`, and trigger JetBrains Rename (`shift-f6`).
    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.focus(&fixture.top_editor.focus_handle(cx), cx);
        fixture.top_editor.update(cx, |state, cx| {
            state.set_selected_range(dout_offset..dout_offset, cx);
        });
        window.render_frame(cx);
        window.press("shift-f6", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let session = fixture.top_panel.read(cx).rename_session().unwrap();
        assert_eq!(session.target.current_name, "dout");
        assert_eq!(session.target.occurrence_count, 3);
        assert_eq!(session.target.file_count, 2);

        // Enter valid new name and submit with Enter.
        let rename_input = fixture.top_panel.read(cx).rename_input.clone();
        rename_input.update(cx, |input, cx| {
            input.set_value("result_out", window, cx);
        });
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(fixture.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(fixture.top_panel.read(cx).rename_session().is_none());

        let expected_top = TOP_SOURCE.replace("inst.dout", "inst.result_out");
        let expected_child = CHILD_SOURCE.replace("dout", "result_out");
        assert_eq!(fixture.top_editor.read(cx).value().as_ref(), expected_top);

        let docs = fixture.shell.read(cx).shared.documents.borrow();
        let top_doc = docs.get(fixture.top_file).unwrap();
        let child_doc = docs.get(fixture.child_file).unwrap();
        assert_eq!(top_doc.text, expected_top);
        assert_eq!(child_doc.text, expected_child);
        assert!(top_doc.dirty);
        assert!(child_doc.dirty);
    })
    .unwrap();

    // Advance clock past autosave delay and confirm BOTH open & closed files save to disk.
    cx.executor().advance_clock(Duration::from_millis(1200));
    cx.run_until_parked();

    let disk_top = fs::read_to_string(fixture.directory.0.join("source/alchitry_top.luc")).unwrap();
    let disk_child = fs::read_to_string(fixture.directory.0.join("source/child.luc")).unwrap();
    assert!(disk_top.contains("inst.result_out"));
    assert!(!disk_top.contains("inst.dout"));
    assert!(disk_child.contains("output result_out"));
    assert!(disk_child.contains("result_out = din"));
    assert!(!disk_child.contains("dout"));
}
