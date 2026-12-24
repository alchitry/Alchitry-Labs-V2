use std::{fs, path::PathBuf};

use gpui_kit::{
    AppContext, Context, Entity, Focusable, TestAppContext, WindowHandle,
    base::Root,
    component::{
        ActiveTheme,
        input::{Editor, EditorState},
    },
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{ui::EditorSearchBar, workspace::WorkspaceShell};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn open_top_editor_with_source(
    cx: &mut TestAppContext,
    source: &str,
) -> (
    TestDirectory,
    PathBuf,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Entity<EditorState>,
) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, source).unwrap();
    let (window_handle, shell) = workspace(cx);
    let editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone()
        })
        .unwrap();
    (directory, top_path, window_handle, shell, editor)
}

fn open_search_bar_with_source(
    cx: &mut TestAppContext,
    source: &str,
) -> (
    TestDirectory,
    WindowHandle<Root>,
    Entity<EditorState>,
    Entity<EditorSearchBar>,
) {
    let (directory, _top_path, window_handle, shell, editor) =
        open_top_editor_with_source(cx, source);
    let search_bar = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let search_bar = shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .search_bar
                .clone();
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            window.press(&mod_key("f"), cx);
            window.render_frame(cx);
            search_bar
        })
        .unwrap();
    (directory, window_handle, editor, search_bar)
}

#[gpui_kit::test]
fn editor_fold_icon_is_larger_centered_and_spaced_from_line_numbers(cx: &mut TestAppContext) {
    let (_directory, top_path, window_handle, shell, _) = open_top_editor_with_source(
        cx,
        "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8b0\n    }\n}\n",
    );

    cx.update_window(window_handle.into(), |_, window, cx| {
        let top_id = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .iter()
            .find(|document| document.path == top_path)
            .unwrap()
            .id;
        let panel = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == top_id)
            .unwrap()
            .panel
            .clone();
        let editor = panel.read(cx).editor.clone();
        editor.update(cx, |state, cx| state.set_selected_range(0..0, cx));
        window.render_frame(cx);

        let fold_icon = window.find(("editor-fold-icon", 0usize)).bounds();
        let row = editor
            .read(cx)
            .row_bounds(0)
            .expect("first editor row should be visible");
        assert!(
            (fold_icon.size.width - px(16.)).abs() <= px(0.5),
            "fold icon should be 16px wide, got {fold_icon:?}"
        );
        assert!(
            (fold_icon.center().y - row.center().y).abs() <= px(0.5),
            "fold icon should be vertically centered on its row: {fold_icon:?} vs {row:?}"
        );
        assert!(
            fold_icon.left() >= row.left() - px(9.),
            "fold icon should sit in the gap after the line number: {fold_icon:?} vs {row:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_gutter_adds_extra_margin_over_default_gutter_style(cx: &mut TestAppContext) {
    let (_directory, _top_path, window_handle, _shell, editor) =
        open_top_editor_with_source(cx, "module x() {}\n");

    let actual_offset = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = editor.read(cx);
            let char_bounds = state.range_to_bounds(&(0..1)).unwrap();
            char_bounds.left() - state.input_bounds().left()
        })
        .unwrap();

    struct DefaultGutterProbe(Entity<EditorState>);
    impl gpui_kit::Render for DefaultGutterProbe {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            cx: &mut Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            use gpui_kit::{ParentElement as _, Styled as _};
            gpui_kit::div()
                .size_full()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(cx.theme().mono_font_size)
                .child(Editor::new(&self.0).size_full())
        }
    }

    let mut default_state = None;
    let probe_window = cx.open_window(size(px(800.), px(600.)), |window, cx| {
        let state = cx.new(|cx| {
            EditorState::new(window, cx)
                .line_number(true)
                .folding(true)
                .indent_guides(false)
                .default_value("module x() {}\n")
        });
        default_state = Some(state.clone());
        let view = cx.new(|_| DefaultGutterProbe(state));
        Root::new(view, window, cx)
    });
    let default_state = default_state.unwrap();
    let default_offset = cx
        .update_window(probe_window.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = default_state.read(cx);
            let char_bounds = state.range_to_bounds(&(0..1)).unwrap();
            char_bounds.left() - state.input_bounds().left()
        })
        .unwrap();

    let delta = actual_offset - default_offset;
    assert!(
        (delta - px(5.)).abs() <= px(0.5),
        "expected ~5px extra gutter margin (11px vs 6px default), got delta={delta:?} (actual={actual_offset:?}, default={default_offset:?})"
    );
}

#[gpui_kit::test]
fn editor_code_folding_hides_and_restores_interior_lines(cx: &mut TestAppContext) {
    let (_directory, _top_path, window_handle, _shell, editor) = open_top_editor_with_source(
        cx,
        "module alchitry_top (input clk) {\n    always {\n        sig x\n        x = clk\n    }\n}\n",
    );

    cx.update_window(window_handle.into(), |_, window, cx| {
        let candidates = editor.read(cx).fold_candidates();
        assert!(candidates.iter().any(|range| range.start_line == 0));
        assert!(candidates.iter().any(|range| range.start_line == 1));
        let inner_start = editor.read(cx).value().find("sig x").unwrap();
        let closing_brace = editor.read(cx).value().rfind('}').unwrap();
        let before_close_bounds = editor
            .read(cx)
            .range_to_bounds(&(closing_brace..closing_brace + 1))
            .expect("closing brace bounds before fold");
        assert!(
            editor
                .read(cx)
                .range_to_bounds(&(inner_start..inner_start + 5))
                .is_some()
        );

        editor.update(cx, |state, cx| {
            assert!(state.set_folded(0, true, cx));
        });
        window.render_frame(cx);
        let after_close_bounds = editor
            .read(cx)
            .range_to_bounds(&(closing_brace..closing_brace + 1))
            .expect("closing brace bounds while folded");
        assert!(
            after_close_bounds.top() < before_close_bounds.top(),
            "expected closing brace to move up when line 0 is folded: before={before_close_bounds:?}, after={after_close_bounds:?}"
        );
        assert!(
            editor
                .read(cx)
                .range_to_bounds(&(inner_start..inner_start + 5))
                .is_none(),
            "expected interior folded line to be hidden"
        );

        editor.update(cx, |state, cx| {
            assert!(state.set_folded(0, false, cx));
        });
        window.render_frame(cx);
        let restored_close_bounds = editor
            .read(cx)
            .range_to_bounds(&(closing_brace..closing_brace + 1))
            .expect("closing brace bounds after unfold");
        assert!((restored_close_bounds.top() - before_close_bounds.top()).abs() <= px(0.5));

        // Moving cursor onto '(' updates bracket matching without error.
        let open_paren = editor.read(cx).value().find('(').unwrap();
        editor.update(cx, |state, cx| {
            state.set_selected_range(open_paren..open_paren, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_format_document_shortcut_formats_and_supports_undo(cx: &mut TestAppContext) {
    let (_directory, _top_path, window_handle, _shell, editor) = open_top_editor_with_source(
        cx,
        "module alchitry_top (input clk) {\n    always {\n        sig x\n        x = clk\n    }\n}\n",
    );

    cx.update_window(window_handle.into(), |_, window, cx| {
        let focus_handle = editor.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        window.press(&mod_key("a"), cx);
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
            "module alchitry_top (input clk) {\nalways {\nsig x\nx=clk\n}\n}\n".to_owned(),
        ));
        window.press(&mod_key("v"), cx);
        window.render_frame(cx);
        assert!(
            editor.read(cx).value().contains("\nx=clk\n"),
            "expected unformatted paste to apply, got:\n{}",
            editor.read(cx).value()
        );
    })
    .unwrap();

    // Let background analysis update the unformatted text before running format via shortcut.
    std::thread::sleep(std::time::Duration::from_millis(80));
    cx.update_window(window_handle.into(), |_, window, cx| {
        let focus_handle = editor.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        window.press(&mod_key("alt-l"), cx);
    })
    .unwrap();

    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(10));
        cx.run_until_parked();
        let done = cx
            .update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
                editor
                    .read(cx)
                    .value()
                    .contains("    always {\n        sig x")
            })
            .unwrap();
        if done {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let formatted = editor.read(cx).value().to_string();
        assert!(
            formatted.contains("    always {\n        sig x"),
            "expected formatted Lucid indentation, got:\n{formatted}"
        );
        let focus_handle = editor.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        window.press(&mod_key("z"), cx);
        window.render_frame(cx);
        let undone = editor.read(cx).value().to_string();
        assert!(
            undone.contains("\nx=clk\n"),
            "expected undo after format to revert buffer, got:\n{undone}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn formatting_preserves_caret_and_scroll_position(cx: &mut TestAppContext) {
    let mut source = String::from("module alchitry_top (input clk) {\nalways {\nsig target = 0\n");
    for line in 0..80 {
        source.push_str(&format!("// before {line}\n"));
    }
    source.push_str("target=clk\n");
    for line in 0..80 {
        source.push_str(&format!("// after {line}\n"));
    }
    source.push_str("}\n}\n");

    let (_directory, _top_path, window_handle, shell, editor) =
        open_top_editor_with_source(cx, &source);
    let panel = cx.update(|cx| shell.read(cx).editor_panels[0].panel.clone());

    let target_offset = source.find("target=clk").unwrap() + 3;
    let (scroll_before, caret_y_before) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (line_height, viewport_height) = {
                let state = editor.read(cx);
                (
                    f64::from(f32::from(
                        state.line_height().unwrap_or_else(|| window.line_height()),
                    )),
                    f64::from(f32::from(state.input_bounds().size.height)),
                )
            };
            let target_line = source[..target_offset]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count() as f64;
            editor.update(cx, |state, cx| {
                state.set_selected_range(target_offset..target_offset, cx);
                state.set_scroll_y_f64(
                    (viewport_height * 0.5 - target_line * line_height).min(0.0),
                    cx,
                );
            });
            window.render_frame(cx);
            let bounds = editor
                .read(cx)
                .range_to_bounds(&(target_offset..target_offset + 1))
                .expect("caret target should be visible before formatting");
            (editor.read(cx).scroll_y_f64(), bounds.top())
        })
        .unwrap();
    assert!(scroll_before < -100.0);

    std::thread::sleep(std::time::Duration::from_millis(100));
    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| panel.format_document(window, cx));
    })
    .unwrap();

    for _ in 0..50 {
        cx.run_until_parked();
        let formatted = cx
            .update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
                editor.read(cx).value().contains("        target = clk")
            })
            .unwrap();
        if formatted {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let text = editor.read(cx).value().to_string();
        let formatted_target = text
            .find("target = clk")
            .expect("expected the target statement to be formatted");
        assert_eq!(editor.read(cx).cursor(), formatted_target + 3);
        assert!(
            (editor.read(cx).scroll_y_f64() - scroll_before).abs() < 2.0,
            "expected scroll position {scroll_before}, got {}",
            editor.read(cx).scroll_y_f64()
        );
        let caret_bounds = editor
            .read(cx)
            .range_to_bounds(&(formatted_target + 3..formatted_target + 4))
            .expect("caret target should remain visible after formatting");
        assert!(
            (caret_bounds.top() - caret_y_before).abs() < px(2.0),
            "expected caret to stay at y={caret_y_before:?}, got {:?}",
            caret_bounds.top()
        );
    })
    .unwrap();
}

const SEARCH_FIXTURE: &str = "module alchitry_top () {\n    sig foo = 8h01;\n    sig FOO = 8h02;\n    sig foo_bar = 8hFF;\n}\n";

#[gpui_kit::test]
fn editor_search_bar_filters_with_case_whole_word_and_regex_toggles(cx: &mut TestAppContext) {
    let (_directory, window_handle, _editor, search_bar) =
        open_search_bar_with_source(cx, SEARCH_FIXTURE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(search_bar.read(cx).is_open());

        let case_btn = window.find("search-case-sensitive");
        let word_btn = window.find("search-whole-word");
        let regex_btn = window.find("search-regex");
        assert!(case_btn.visible());
        assert!(word_btn.visible());
        assert!(regex_btn.visible());
        assert!(window.find_by_label("Match Case").visible());
        assert!(window.find_by_label("Match Whole Word").visible());
        assert!(window.find_by_label("Use Regular Expression").visible());
        assert!(case_btn.bounds().size.width >= px(24.));
        assert!(word_btn.bounds().size.width >= px(24.));
        assert!(regex_btn.bounds().size.width >= px(24.));

        window.input("foo", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(search_bar.read(cx).query(cx), "foo");
        assert_eq!(search_bar.read(cx).match_count(), 3);

        // Toggle Match Case: only lowercase `foo` and `foo_bar`.
        window.click("search-case-sensitive", cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_case_sensitive());
        assert_eq!(search_bar.read(cx).match_count(), 2);

        // Toggle Match Whole Word: only standalone `foo`.
        window.click("search-whole-word", cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_whole_word());
        assert_eq!(search_bar.read(cx).match_count(), 1);

        // Toggle Regex and match hex literals `8h([0-9A-F]{2})`.
        window.click("search-whole-word", cx);
        window.click("search-regex", cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_regex());
        window.press(&mod_key("f"), cx);
        window.input(r"8h([0-9A-F]{2})", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, _window, cx| {
        assert_eq!(search_bar.read(cx).match_count(), 3);
        assert!(search_bar.read(cx).regex_error().is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_search_bar_replace_all_expands_regex_capture_groups(cx: &mut TestAppContext) {
    let (_directory, window_handle, editor, search_bar) =
        open_search_bar_with_source(cx, SEARCH_FIXTURE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("search-regex", cx);
        window.render_frame(cx);
        window.press(&mod_key("f"), cx);
        window.input(r"8h([0-9A-F]{2})", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(search_bar.read(cx).match_count(), 3);
        window.click("search-replace-mode", cx);
        window.render_frame(cx);
        window.input("16h00$1", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("search-replace-all", cx);
        window.render_frame(cx);
        let updated = editor.read(cx).value().to_string();
        assert!(updated.contains("sig foo = 16h0001;"));
        assert!(updated.contains("sig FOO = 16h0002;"));
        assert!(updated.contains("sig foo_bar = 16h00FF;"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_search_bar_reports_invalid_regex_and_escape_restores_editor_focus(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, editor, search_bar) =
        open_search_bar_with_source(cx, SEARCH_FIXTURE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("search-regex", cx);
        window.render_frame(cx);
        window.press(&mod_key("f"), cx);
        window.input("[unclosed", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(search_bar.read(cx).match_count(), 0);
        assert!(search_bar.read(cx).regex_error().is_some());

        // Escape closes the search bar and returns focus to the editor.
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!search_bar.read(cx).is_open());
        assert!(editor.focus_handle(cx).is_focused(window));
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_toggle_line_comment_single_line_advances_cursor_and_supports_undo(
    cx: &mut TestAppContext,
) {
    let source = "module alchitry_top (input clk) {\n    always {\n        sig a\n        sig b\n        sig c\n    }\n}\n";
    let (_directory, _top_path, window_handle, _shell, editor) =
        open_top_editor_with_source(cx, source);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let focus_handle = editor.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
        let sig_a_offset = source.find("sig a").unwrap() + 2; // column 10 ("        si|g a")
        editor.update(cx, |state, cx| {
            state.set_selected_range(sig_a_offset..sig_a_offset, cx);
        });
        window.render_frame(cx);

        window.press(&mod_key("/"), cx);
        window.render_frame(cx);

        let after_first = editor.read(cx).value().to_string();
        assert_eq!(
            after_first,
            "module alchitry_top (input clk) {\n    always {\n        // sig a\n        sig b\n        sig c\n    }\n}\n"
        );
        let sig_b_offset = after_first.find("sig b").unwrap() + 2;
        assert_eq!(editor.read(cx).selected_range(), sig_b_offset..sig_b_offset);

        // Pressing again comments `sig b` and moves the cursor down to `sig c`.
        window.press(&mod_key("/"), cx);
        window.render_frame(cx);

        let after_second = editor.read(cx).value().to_string();
        assert_eq!(
            after_second,
            "module alchitry_top (input clk) {\n    always {\n        // sig a\n        // sig b\n        sig c\n    }\n}\n"
        );
        let sig_c_offset = after_second.find("sig c").unwrap() + 2;
        assert_eq!(editor.read(cx).selected_range(), sig_c_offset..sig_c_offset);

        // Each comment action is its own undo step.
        window.press(&mod_key("z"), cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().to_string(), after_first);

        window.press(&mod_key("z"), cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().to_string(), source);
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_toggle_line_comment_multi_line_selection_preserves_selection_and_caret(
    cx: &mut TestAppContext,
) {
    let source = "module alchitry_top (input clk) {\n    always {\n        sig a\n        sig b\n        sig c\n    }\n}\n";
    let (_directory, _top_path, window_handle, _shell, editor) =
        open_top_editor_with_source(cx, source);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let focus_handle = editor.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
        let sel_start = source.find("sig a").unwrap();
        let sel_end = source.find("sig b").unwrap() + 5;
        editor.update(cx, |state, cx| {
            state.set_selected_range(sel_start..sel_end, cx);
        });
        window.render_frame(cx);

        window.press(&mod_key("/"), cx);
        window.render_frame(cx);

        let commented = editor.read(cx).value().to_string();
        assert_eq!(
            commented,
            "module alchitry_top (input clk) {\n    always {\n        // sig a\n        // sig b\n        sig c\n    }\n}\n"
        );
        let expected_start = commented.find("sig a").unwrap();
        let expected_end = commented.find("sig b").unwrap() + 5;
        assert_eq!(
            editor.read(cx).selected_range(),
            expected_start..expected_end,
            "multi-line selection should stay on the commented lines"
        );
        assert_eq!(
            editor.read(cx).cursor_position().line,
            3,
            "caret should remain on the last selected line instead of advancing"
        );

        // Pressing Ctrl+/ again immediately uncomments without re-selecting and restores selection.
        window.press(&mod_key("/"), cx);
        window.render_frame(cx);

        assert_eq!(editor.read(cx).value().to_string(), source);
        assert_eq!(editor.read(cx).selected_range(), sel_start..sel_end);
        assert_eq!(editor.read(cx).cursor_position().line, 3);

        // Undo reverts back to the commented state.
        window.press(&mod_key("z"), cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().to_string(), commented);
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_toggle_line_comment_ignores_search_bar_focus(cx: &mut TestAppContext) {
    let (_directory, window_handle, editor, search_bar) =
        open_search_bar_with_source(cx, SEARCH_FIXTURE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(search_bar.read(cx).is_open());
        window.press(&mod_key("/"), cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().to_string(), SEARCH_FIXTURE);
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_escape_closes_search_bar_when_editor_is_focused(cx: &mut TestAppContext) {
    let (_directory, window_handle, editor, search_bar) =
        open_search_bar_with_source(cx, SEARCH_FIXTURE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_open());
        assert!(editor.focus_handle(cx).is_focused(window));

        window.press("escape", cx);
        window.render_frame(cx);
        assert!(
            !search_bar.read(cx).is_open(),
            "Escape while editor is focused should close the search bar"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_replace_shortcut_opens_and_keeps_replace_mode_across_presets(cx: &mut TestAppContext) {
    let (_directory, _top_path, window_handle, shell, editor) =
        open_top_editor_with_source(cx, SEARCH_FIXTURE);
    let search_bar = cx.update(|cx| {
        shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .search_bar
            .clone()
    });

    cx.update_window(window_handle.into(), |_, window, cx| {
        // Empty query + closed bar: JetBrains Ctrl/Cmd+R opens both Search and Replace rows.
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press(&mod_key("r"), cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_open());
        assert!(
            search_bar.read(cx).replace_mode(),
            "Replace shortcut should open search bar in replace mode"
        );
        assert!(window.try_find("search-replace-input").is_some());
        let toggle_replace_bounds = window.find("search-replace-mode").bounds();
        let search_input_bounds = window.find("search-query-input").bounds();
        let replace_input_bounds = window.find("search-replace-input").bounds();
        let replace_one_bounds = window.find("search-replace-one").bounds();
        assert!(
            toggle_replace_bounds.right() <= search_input_bounds.left(),
            "toggle replace button ({toggle_replace_bounds:?}) should sit to the left of search input ({search_input_bounds:?})"
        );
        assert!(
            (f32::from(replace_input_bounds.left()) - f32::from(search_input_bounds.left())).abs()
                <= 1.0,
            "replace input left ({:?}) should align with search input left ({:?})",
            replace_input_bounds.left(),
            search_input_bounds.left()
        );
        assert!(
            (f32::from(replace_input_bounds.size.width) - f32::from(search_input_bounds.size.width))
                .abs()
                <= 1.0,
            "replace input width ({:?}) should match search input width ({:?})",
            replace_input_bounds.size.width,
            search_input_bounds.size.width
        );
        assert!(
            (f32::from(toggle_replace_bounds.center().y)
                - f32::from(search_input_bounds.center().y))
            .abs()
                <= 1.0,
            "toggle replace button vertical center ({:?}) should align with search input ({:?})",
            toggle_replace_bounds.center().y,
            search_input_bounds.center().y
        );
        assert!(
            (f32::from(replace_one_bounds.center().y) - f32::from(replace_input_bounds.center().y))
                .abs()
                <= 1.0,
            "replace button vertical center ({:?}) should align with replace input ({:?})",
            replace_one_bounds.center().y,
            replace_input_bounds.center().y
        );

        // Pressing Replace again while focused inside the search bar must keep replace mode open.
        window.press(&mod_key("r"), cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_open());
        assert!(search_bar.read(cx).replace_mode());
        assert!(window.try_find("search-replace-input").is_some());

        // Close and reopen Replace with text selected: query populates and replace input receives focus.
        window.press("escape", cx);
        window.render_frame(cx);
        let foo_start = editor.read(cx).value().find("foo").unwrap();
        editor.update(cx, |state, cx| {
            state.set_selected_range(foo_start..foo_start + 3, cx);
        });
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press(&mod_key("r"), cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).replace_mode());
        assert_eq!(search_bar.read(cx).query(cx), "foo");
        window.input("baz", cx);
        window.render_frame(cx);
        assert_eq!(
            search_bar.read(cx).query(cx),
            "foo",
            "typing after Replace with selected text should go to replace input, not overwrite query"
        );

        // Switching to VS Code preset rebinds Replace (Ctrl+H / Cmd+Alt+F).
        window.press("escape", cx);
        window.render_frame(cx);
        crate::workspace::shortcuts::apply_keybindings(
            crate::services::settings::KeymapPreset::VsCode,
            &std::collections::BTreeMap::new(),
            cx,
        );
        let vscode_replace = if cfg!(target_os = "macos") {
            "cmd-alt-f"
        } else {
            "ctrl-h"
        };
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press(vscode_replace, cx);
        window.render_frame(cx);
        assert!(search_bar.read(cx).is_open());
        assert!(search_bar.read(cx).replace_mode());
        assert!(window.try_find("search-replace-input").is_some());
    })
    .unwrap();
}
