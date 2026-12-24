use alchitry_project::{NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, EntityInputHandler, Focusable, MouseButton, MouseDownEvent, TestAppContext, point,
    px, test::TestWindowExt,
};

use crate::workspace::command_palette::PaletteMode;

use super::support::{open_project_for_ui_test, project, workspace};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

#[gpui_kit::test]
fn quick_open_fuzzy_filters_navigates_and_opens_selected_file(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let helper_path = create_project_file(
        &project_path,
        "source/helper_blink.luc",
        NewFileKind::Lucid,
        "module helper_blink {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);

    let (initial_file, helper_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            let initial = shell.read(cx).shared.active_file.borrow().unwrap();
            let helper = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == helper_path)
                .expect("helper file should be loaded")
                .id;
            (initial, helper)
        })
        .unwrap();
    assert_ne!(initial_file, helper_file);

    // Open Quick Open via Cmd/Ctrl+P, fuzzy-search `helper_blink`, and press Enter.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let editor = shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);

        window.press(&mod_key("p"), cx);
        window.render_frame(cx);
        let palette = shell.read(cx).command_palette.clone();
        assert!(palette.read(cx).is_open());
        assert_eq!(palette.read(cx).mode(cx), PaletteMode::QuickOpen);
        assert!(window.try_find("command-palette-modal").is_some());

        // Down/Up moves selection index cleanly.
        window.press("down", cx);
        window.render_frame(cx);
        assert_eq!(palette.read(cx).selected_index(), 1);
        window.press("up", cx);
        window.render_frame(cx);
        assert_eq!(palette.read(cx).selected_index(), 0);

        window.input("hblk", cx);
        window.render_frame(cx);
        assert_eq!(palette.read(cx).selected_index(), 0);
        let first_item = window.find(("command-palette-item", 0usize));
        assert!(
            first_item
                .label()
                .is_some_and(|label| label.contains("helper_blink.luc")),
            "expected helper_blink.luc to rank first, got {:?}",
            first_item.label()
        );

        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let palette = shell.read(cx).command_palette.clone();
        assert!(!palette.read(cx).is_open());
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(helper_file)
        );
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .any(|entry| entry.panel.read(cx).file == helper_file)
        );

        // Escape dismisses Quick Open.
        window.press(&mod_key("p"), cx);
        window.render_frame(cx);
        assert!(palette.read(cx).is_open());
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!palette.read(cx).is_open());

        // Backdrop click outside the modal dismisses Quick Open.
        window.press(&mod_key("p"), cx);
        window.render_frame(cx);
        assert!(palette.read(cx).is_open());
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(MouseDownEvent {
                button: MouseButton::Left,
                position: point(px(16.), px(16.)),
                modifiers: gpui_kit::Modifiers::none(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(!palette.read(cx).is_open());
    })
    .unwrap();
}

#[gpui_kit::test]
fn command_palette_executes_actions_and_supports_gt_switch_from_quick_open(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        let editor = shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);

        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        assert_eq!(shell.read(cx).editor_panels.len(), 1);

        // Open Quick Open and type `>` to switch into Command mode.
        window.press(&mod_key("p"), cx);
        window.render_frame(cx);
        let palette = shell.read(cx).command_palette.clone();
        assert_eq!(palette.read(cx).mode(cx), PaletteMode::QuickOpen);

        window.input(">Toggle Editor Line Wrap", cx);
        window.render_frame(cx);
        assert_eq!(palette.read(cx).mode(cx), PaletteMode::Commands);
        let item = window.find(("command-palette-item", 0usize));
        assert!(
            item.label()
                .is_some_and(|label| label.contains("Toggle Editor Line Wrap")),
            "expected Toggle Editor Line Wrap, got {:?}",
            item.label()
        );

        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            shell.read(cx).shared.editor_line_wrap.get(),
            "executing Toggle Editor Line Wrap from command palette should toggle line wrap"
        );

        // Open Command Palette directly via Cmd/Ctrl+Shift+P and check shortcut pill + execution.
        let editor = shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);

        window.press(&mod_key("shift-p"), cx);
        window.render_frame(cx);
        let palette = shell.read(cx).command_palette.clone();
        assert!(palette.read(cx).is_open());
        assert_eq!(palette.read(cx).mode(cx), PaletteMode::Commands);
        assert_eq!(palette.read(cx).query(cx), ">");

        window.input("Save All Files", cx);
        window.render_frame(cx);
        let save_item = window.find(("command-palette-item", 0usize));
        assert!(
            save_item
                .label()
                .is_some_and(|label| label.contains("Save All Files") && label.contains('(')),
            "expected Save All Files with active shortcut pill, got {:?}",
            save_item.label()
        );

        // Switch query to Split Editor Right and activate.
        window.press(&mod_key("a"), cx);
        window.input(">Split Editor Right", cx);
        window.render_frame(cx);
        window.press("enter", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!shell.read(cx).command_palette.read(cx).is_open());
        assert_eq!(
            shell.read(cx).editor_panels.len(),
            2,
            "Split Editor Right executed from Command Palette should split the editor"
        );
    })
    .unwrap();
}

fn wait_for_project_search(
    cx: &mut TestAppContext,
    window_handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    search_panel: &gpui_kit::Entity<crate::panels::ProjectSearchPanel>,
) {
    for _ in 0..40 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(25));
        cx.run_until_parked();
        let done = cx
            .update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
                !search_panel.read(cx).is_searching()
            })
            .unwrap();
        if done {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("project search did not finish in time");
}

#[gpui_kit::test]
fn project_search_reflects_unsaved_edits_navigates_to_match_and_replaces_across_files(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (_directory, project_path) = project();
    let helper_path = create_project_file(
        &project_path,
        "source/bus_helper.luc",
        NewFileKind::Lucid,
        "module bus_helper {\n    sig shared_bus_sig[4]\n    sig SHARED_BUS_SIG[4]\n    sig shared_bus_sig_ext[4]\n}\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);

    let (top_file, helper_file, top_editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let top_file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| {
                        !doc.read_only
                            && doc
                                .path
                                .file_name()
                                .is_some_and(|name| name == "alchitry_top.luc")
                    })
                    .expect("alchitry_top.luc should be loaded")
                    .id;
                let helper_file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| doc.path == helper_path)
                    .expect("bus_helper.luc should be loaded")
                    .id;
                let top_panel = shell
                    .open_file(top_file, window, cx)
                    .expect("alchitry_top.luc should open");
                let top_editor = top_panel.read(cx).editor.clone();
                (top_file, helper_file, top_editor)
            })
        })
        .unwrap();

    // Make an unsaved edit in `alchitry_top.luc` containing `shared_bus_sig`.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.focus(&top_editor.focus_handle(cx), cx);
        window.render_frame(cx);
        let current_len = top_editor.read(cx).value().len();
        top_editor.update(cx, |state, cx| {
            state.replace_text_in_range(
                Some(current_len..current_len),
                "\n// shared_bus_sig unsaved note\n",
                window,
                cx,
            );
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let search_panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            assert!(
                shell
                    .read(cx)
                    .shared
                    .documents
                    .borrow()
                    .get(top_file)
                    .unwrap()
                    .text
                    .contains("shared_bus_sig"),
                "unsaved edit in alchitry_top.luc should be reflected in DocumentStore"
            );

            // Open Find in Project via Cmd/Ctrl+Shift+F.
            window.focus(&top_editor.focus_handle(cx), cx);
            window.render_frame(cx);
            window.press(&mod_key("shift-f"), cx);
            window.render_frame(cx);
            assert!(window.try_find("project-search-panel").is_some());

            window.input("shared_bus_sig", cx);
            window.render_frame(cx);
            shell.read(cx).search_panel.clone()
        })
        .unwrap();
    wait_for_project_search(cx, window_handle, &search_panel);

    cx.update_window(window_handle.into(), |_, window, cx| {
        // Unsaved match in top_file (1) + 3 case-insensitive matches in bus_helper.luc = 4.
        assert_eq!(search_panel.read(cx).results().total_matches, 4);
        assert_eq!(search_panel.read(cx).results().files.len(), 2);

        // Toggle Case Sensitive -> excludes SHARED_BUS_SIG (3 matches left).
        window.click("project-search-case-sensitive", cx);
        window.render_frame(cx);
    })
    .unwrap();
    wait_for_project_search(cx, window_handle, &search_panel);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(search_panel.read(cx).results().total_matches, 3);

        // Toggle Whole Word -> excludes shared_bus_sig_ext (2 matches left: 1 in each file).
        window.click("project-search-whole-word", cx);
        window.render_frame(cx);
    })
    .unwrap();
    wait_for_project_search(cx, window_handle, &search_panel);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(search_panel.read(cx).results().total_matches, 2);

        // Clicking the match in `bus_helper.luc` opens it and selects `shared_bus_sig`.
        let helper_match_ix = search_panel
            .read(cx)
            .results()
            .files
            .iter()
            .flat_map(|group| group.matches.iter())
            .position(|matched| matched.file == helper_file)
            .expect("should find match in bus_helper.luc");
        window.click(("project-search-match", helper_match_ix), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(helper_file)
        );
        let helper_editor = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == helper_file)
            .expect("bus_helper.luc should now be open")
            .panel
            .read(cx)
            .editor
            .clone();
        assert_eq!(helper_editor.read(cx).selected_text(), "shared_bus_sig");

        // Expand Replace row and run Replace All across both project files.
        window.click("project-search-toggle-replace", cx);
        window.render_frame(cx);
        assert!(shell.read(cx).search_panel.read(cx).is_replace_expanded());

        window.input("renamed_bus_sig", cx);
        window.render_frame(cx);
        window.click("project-search-replace-all", cx);
    })
    .unwrap();
    wait_for_project_search(cx, window_handle, &search_panel);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(search_panel.read(cx).results().total_matches, 0);
        assert!(
            search_panel
                .read(cx)
                .replace_feedback()
                .is_some_and(|msg| msg.contains("Replaced 2 occurrences in 2 files.")),
            "unexpected replace feedback: {:?}",
            search_panel.read(cx).replace_feedback()
        );
        assert!(
            shell.read(cx).autosave_task.is_some(),
            "Replace All should schedule autosave"
        );

        let docs = shell.read(cx).shared.documents.borrow();
        let top_text = &docs.get(top_file).unwrap().text;
        let helper_text = &docs.get(helper_file).unwrap().text;
        assert!(top_text.contains("renamed_bus_sig"));
        assert!(!top_text.contains("shared_bus_sig"));
        assert!(helper_text.contains("sig renamed_bus_sig[4]"));
        assert!(helper_text.contains("sig SHARED_BUS_SIG[4]"));
        assert!(helper_text.contains("sig shared_bus_sig_ext[4]"));
        drop(docs);

        // Open editor buffers are synchronized immediately.
        assert!(top_editor.read(cx).value().contains("renamed_bus_sig"));

        // Invalid regex displays an error cleanly.
        window.click("project-search-regex", cx);
        window.click("project-search-query-input", cx);
        window.press(&mod_key("a"), cx);
        window.input("[unclosed", cx);
        window.render_frame(cx);
    })
    .unwrap();
    wait_for_project_search(cx, window_handle, &search_panel);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(search_panel.read(cx).results().error.is_some());
        assert!(window.try_find("project-search-error").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn replace_in_project_shortcut_opens_replace_row_and_focuses_replace_with_selection(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    let (top_editor, search_panel) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let top_file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| {
                        !doc.read_only
                            && doc
                                .path
                                .file_name()
                                .is_some_and(|name| name == "alchitry_top.luc")
                    })
                    .expect("alchitry_top.luc should be loaded")
                    .id;
                let top_panel = shell
                    .open_file(top_file, window, cx)
                    .expect("alchitry_top.luc should open");
                let top_editor = top_panel.read(cx).editor.clone();
                let search_panel = shell.search_panel.clone();
                (top_editor, search_panel)
            })
        })
        .unwrap();

    // Pressing JetBrains Cmd/Ctrl+Shift+R with an empty query expands replace and focuses query input.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.focus(&top_editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press(&mod_key("shift-r"), cx);
        window.render_frame(cx);

        assert!(window.try_find("project-search-panel").is_some());
        assert!(search_panel.read(cx).is_replace_expanded());
        assert!(window.try_find("project-search-replace-input").is_some());

        let toggle_replace_bounds = window.find("project-search-toggle-replace").bounds();
        let query_input_bounds = window.find("project-search-query-input").bounds();
        let replace_input_bounds = window.find("project-search-replace-input").bounds();
        let replace_all_bounds = window.find("project-search-replace-all").bounds();
        assert!(
            toggle_replace_bounds.right() <= query_input_bounds.left(),
            "project toggle replace button ({toggle_replace_bounds:?}) should sit to the left of search input ({query_input_bounds:?})"
        );
        assert!(
            (f32::from(replace_input_bounds.left()) - f32::from(query_input_bounds.left())).abs()
                <= 1.0,
            "project replace input left ({:?}) should align with search input left ({:?})",
            replace_input_bounds.left(),
            query_input_bounds.left()
        );
        assert!(
            (f32::from(replace_input_bounds.size.width) - f32::from(query_input_bounds.size.width))
                .abs()
                <= 1.0,
            "project replace input width ({:?}) should match search input width ({:?})",
            replace_input_bounds.size.width,
            query_input_bounds.size.width
        );
        assert!(
            (f32::from(toggle_replace_bounds.center().y) - f32::from(query_input_bounds.center().y))
                .abs()
                <= 1.0,
            "project toggle replace button vertical center ({:?}) should align with search input ({:?})",
            toggle_replace_bounds.center().y,
            query_input_bounds.center().y
        );
        assert!(
            (f32::from(replace_all_bounds.center().y) - f32::from(replace_input_bounds.center().y))
                .abs()
                <= 1.0,
            "project replace all button vertical center ({:?}) should align with replace input ({:?})",
            replace_all_bounds.center().y,
            replace_input_bounds.center().y
        );

        window.input("clk", cx);
        window.render_frame(cx);
        assert_eq!(search_panel.read(cx).query_input.read(cx).value(), "clk");
        assert_eq!(search_panel.read(cx).replace_input.read(cx).value(), "");

        // Pressing Cmd/Ctrl+Shift+R with selected text in the editor populates query and focuses replace input.
        let text = top_editor.read(cx).value().to_string();
        let target = "alchitry_top";
        let start = text
            .find(target)
            .expect("alchitry_top should exist in template");
        top_editor.update(cx, |state, cx| {
            state.set_selected_range(start..start + target.len(), cx);
        });
        window.focus(&top_editor.focus_handle(cx), cx);
        window.render_frame(cx);

        window.press(&mod_key("shift-r"), cx);
        window.render_frame(cx);
        assert!(search_panel.read(cx).is_replace_expanded());
        assert_eq!(search_panel.read(cx).query_input.read(cx).value(), target);

        window.input("custom_top", cx);
        window.render_frame(cx);
        assert_eq!(
            search_panel.read(cx).query_input.read(cx).value(),
            target,
            "typing after Replace in Project with selection should go to replace input"
        );
        assert_eq!(
            search_panel.read(cx).replace_input.read(cx).value(),
            "custom_top"
        );

        // Find in Project collapses replace mode back to find-only.
        window.press(&mod_key("shift-f"), cx);
        window.render_frame(cx);
        assert!(!search_panel.read(cx).is_replace_expanded());
        assert!(window.try_find("project-search-replace-input").is_none());

        // Switching to VS Code preset rebinds Replace in Project to Cmd/Ctrl+Shift+H.
        crate::workspace::shortcuts::apply_keybindings(
            crate::services::settings::KeymapPreset::VsCode,
            &std::collections::BTreeMap::new(),
            cx,
        );
        window.focus(&top_editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press(&mod_key("shift-h"), cx);
        window.render_frame(cx);
        assert!(search_panel.read(cx).is_replace_expanded());
        assert!(window.try_find("project-search-replace-input").is_some());
    })
    .unwrap();
}
