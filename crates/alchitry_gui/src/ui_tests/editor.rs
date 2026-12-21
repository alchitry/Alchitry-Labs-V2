use std::fs;

use gpui_kit::{
    AppContext, Focusable, TestAppContext,
    component::ActiveTheme,
    px,
    test::{TestQueryExt, TestWindowExt},
};

use crate::workspace::code_gutter_style;

use super::support::{open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn editor_fold_icon_is_larger_centered_and_spaced_from_line_numbers(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top (input clk, output led[8]) {\n    always {\n        led = 8b0\n    }\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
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
fn editor_gutter_uses_theme_line_number_colors(cx: &mut TestAppContext) {
    let _ = workspace(cx);

    cx.update(|cx| {
        let style = code_gutter_style(cx);
        let highlight = &cx.theme().highlight_theme.style;
        assert_eq!(
            style.line_number_color(),
            highlight.editor_line_number,
            "inactive line number color should use the configured theme color"
        );
        assert_eq!(
            style.active_line_number_color(),
            highlight.editor_active_line_number,
            "active line number color should use the configured theme color"
        );
    });
}

#[gpui_kit::test]
fn editor_line_bands_extend_to_the_right_edge(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top () {\n    always {\n        unknown_sig = 1\n    }\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        let panel = shell.read(cx).editor_panels[0].panel.clone();
        let editor = panel.read(cx).editor.clone();
        let outer = window
            .find(("smooth-scroll-editor", panel.entity_id().as_u64()))
            .bounds();
        let state = editor.read(cx);
        let first_row = state
            .row_bounds(0)
            .expect("first editor row should be visible");
        let diagnostic_row = state
            .row_bounds(2)
            .expect("diagnostic editor row should be visible");

        let first_strips = crate::ui::band_side_strips(outer, first_row);
        assert!(
            first_strips
                .iter()
                .all(|bounds| bounds.top() >= first_row.top())
        );
        assert!(
            first_strips
                .iter()
                .any(|bounds| bounds.right() == outer.right())
        );

        let diagnostic_strips = crate::ui::band_side_strips(outer, diagnostic_row);
        assert!(
            diagnostic_strips
                .iter()
                .any(|bounds| bounds.right() == outer.right())
        );
        assert!(
            !diagnostic_strips
                .iter()
                .any(|bounds| bounds.top() == outer.top())
        );

        assert!(cx.theme().highlight_theme.style.editor_background.is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn code_folding_bracket_matching_and_formatting_work_in_editor(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top (input clk) {\n    always {\n        sig x\n        x = clk\n    }\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (_panel, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            let panel = shell.read(cx).editor_panels[0].panel.clone();
            let editor = panel.read(cx).editor.clone();
            (panel, editor)
        })
        .unwrap();

    // Folding candidates exist and folding hides interior lines.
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

        // Replace text with unformatted Lucid via user paste, then format via Ctrl+Shift+F and undo.
        let focus_handle = editor.read(cx).focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        let mod_key = |key: &str| {
            if cfg!(target_os = "macos") {
                format!("cmd-{key}")
            } else {
                format!("ctrl-{key}")
            }
        };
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
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-alt-l"
            } else {
                "ctrl-alt-l"
            },
            cx,
        );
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
        #[cfg(target_os = "macos")]
        window.press("cmd-z", cx);
        #[cfg(not(target_os = "macos"))]
        window.press("ctrl-z", cx);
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
    let (directory, project_path) = project();
    let source_path = directory.0.join("project/source/alchitry_top.luc");
    let mut source = String::from("module alchitry_top (input clk) {\nalways {\nsig target = 0\n");
    for line in 0..80 {
        source.push_str(&format!("// before {line}\n"));
    }
    source.push_str("target=clk\n");
    for line in 0..80 {
        source.push_str(&format!("// after {line}\n"));
    }
    source.push_str("}\n}\n");
    fs::write(&source_path, &source).unwrap();

    let (window_handle, shell) = workspace(cx);
    let (panel, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            let panel = shell.read(cx).editor_panels[0].panel.clone();
            let editor = panel.read(cx).editor.clone();
            (panel, editor)
        })
        .unwrap();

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

#[gpui_kit::test]
fn editor_search_bar_supports_case_whole_word_and_regex_toggles(cx: &mut TestAppContext) {
    let mod_key = |key: &str| -> String {
        if cfg!(target_os = "macos") {
            format!("cmd-{key}")
        } else {
            format!("ctrl-{key}")
        }
    };
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top () {\n    sig foo = 8h01;\n    sig FOO = 8h02;\n    sig foo_bar = 8hFF;\n}\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (editor, search_bar) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            let panel = shell.read(cx).editor_panels[0].panel.clone();
            let editor = panel.read(cx).editor.clone();
            let search_bar = panel.read(cx).search_bar.clone();
            window.focus(&editor.focus_handle(cx), cx);
            window.render_frame(cx);
            window.press(&mod_key("f"), cx);
            window.render_frame(cx);
            (editor, search_bar)
        })
        .unwrap();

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

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(search_bar.read(cx).match_count(), 3);
        assert!(search_bar.read(cx).regex_error().is_none());

        // Replace All expands regex capture groups.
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

        // Invalid regex reports an error without panicking.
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
