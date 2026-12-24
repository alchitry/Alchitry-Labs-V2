use std::fs;

use gpui_kit::{
    AppContext, Entity, Focusable, TestAppContext,
    component::dock::PanelId,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::services::settings::{ScrollbarStyle, SettingsStore};

use super::support::{open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn editor_and_console_smooth_scroll_on_wheel_input(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    let (source_editor, output_editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let source_tab = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let top_file = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .info
                    .top_file
                    .unwrap();
                let tab = shell
                    .open_file(top_file, window, cx)
                    .expect("expected open editor tab");

                *shell.shared.status.borrow_mut() = "Build running".to_owned();
                *shell.shared.job_output.borrow_mut() = (0..100)
                    .map(|index| format!("console line {index:03}"))
                    .collect();
                shell.output_panel.update(cx, |_, cx| cx.notify());
                tab
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);

            let source_editor = source_tab.read(cx).editor.clone();
            let long_source = (0..120)
                .map(|index| format!("    sig line_{index:03} = 0;"))
                .collect::<Vec<_>>()
                .join("\n");
            shell.update(cx, |shell, cx| {
                let top_file = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .info
                    .top_file
                    .unwrap();
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_file, long_source);
                source_tab.update(cx, |_, cx| cx.notify());
            });
            window.render_frame(cx);
            source_editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
                state.set_scroll_y_f64(0.0, cx);
            });
            window.render_frame(cx);

            let output_editor = shell.read(cx).output_panel.read(cx).editor.clone();
            output_editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
                state.set_scroll_y_f64(0.0, cx);
            });
            window.render_frame(cx);
            (source_editor, output_editor)
        })
        .unwrap();

    for (label, editor) in [("editor", &source_editor), ("console", &output_editor)] {
        let (target_pos, target_y) = cx
            .update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
                assert_eq!(editor.read(cx).scroll_y_f64(), 0.0);
                let bounds = editor.read(cx).input_bounds();
                let line_height = f64::from(f32::from(
                    editor
                        .read(cx)
                        .line_height()
                        .unwrap_or_else(|| window.line_height()),
                ));
                let pos = bounds.center();
                window.dispatch_event(
                    gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                        position: pos,
                        delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
                        modifiers: window.modifiers(),
                        ..Default::default()
                    }),
                    cx,
                );
                window.render_frame(cx);

                let first_y = editor.read(cx).scroll_y_f64();
                let target_y = -3.0 * line_height;
                assert!(
                    first_y < 0.0 && first_y > target_y + 1.0,
                    "{label}: expected smooth partial first step between 0 and {target_y}, got {first_y}"
                );
                (pos, target_y)
            })
            .unwrap();

        let mut prev_y = cx
            .update_window(window_handle.into(), |_, _, cx| {
                editor.read(cx).scroll_y_f64()
            })
            .unwrap();
        let mut saw_intermediate = false;
        for step in 0..30 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            let current_y = cx
                .update_window(window_handle.into(), |_, window, cx| {
                    if label == "console" && step == 2 {
                        shell.update(cx, |shell, cx| {
                            shell
                                .shared
                                .job_output
                                .borrow_mut()
                                .push("console line 100".to_owned());
                            shell.output_panel.update(cx, |_, cx| cx.notify());
                        });
                    }
                    window.simulate_next_frame(cx);
                    window.render_frame(cx);
                    editor.read(cx).scroll_y_f64()
                })
                .unwrap();
            assert!(
                current_y <= prev_y + 0.01,
                "{label}: scroll moved backwards ({current_y} > {prev_y})"
            );
            if current_y < prev_y - 0.5 && current_y > target_y + 0.5 {
                saw_intermediate = true;
            }
            prev_y = current_y;
            if (current_y - target_y).abs() < 0.3 {
                break;
            }
        }
        assert!(
            saw_intermediate,
            "{label}: expected multiple smooth animation steps"
        );
        assert!(
            (prev_y - target_y).abs() < 0.5,
            "{label}: expected smooth scroll to settle near {target_y}, got {prev_y}"
        );

        // External scroll (e.g., scrollbar drag or jump) cancels active wheel animation cleanly.
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: target_pos,
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);
            editor.update(cx, |state, cx| {
                state.set_scroll_y_f64(-400.0, cx);
            });
            window.render_frame(cx);
            let after_jump = editor.read(cx).scroll_y_f64();
            assert!(
                (after_jump - (-400.0)).abs() < 1.0,
                "{label}: expected immediate jump to -400.0, got {after_jump} (content_height={}, viewport_height={})",
                editor.read(cx).content_height_f64(),
                editor.read(cx).input_bounds().size.height
            );
        })
        .unwrap();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            let after_tick = editor.read(cx).scroll_y_f64();
            assert!(
                (after_tick - (-400.0)).abs() < 1.0,
                "{label}: expected external scroll to stay at -400.0, got {after_tick}"
            );
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn overview_ruler_markers_only_show_when_editor_can_scroll(cx: &mut TestAppContext) {
    use alchitry_diagnostics::{Diagnostic, Origin, Severity};
    use text_size::{TextRange, TextSize};

    let (directory, project_path) = project();
    let source_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&source_path, "module alchitry_top () {}\n").unwrap();
    let (window_handle, shell) = workspace(cx);

    let (panel, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            let panel = shell.read(cx).editor_panels[0].panel.clone();
            panel.update(cx, |panel, cx| {
                panel.shared.editor_scrollbar.set(ScrollbarStyle::Minimal);
                panel.sync_overview_ruler(cx);
            });
            window.render_frame(cx);

            let file = panel.read(cx).file;
            let diagnostic = Diagnostic {
                severity: Severity::Error,
                code: "TEST",
                message: "test diagnostic".to_owned(),
                file,
                range: TextRange::new(TextSize::from(0), TextSize::from(1)),
                labels: Vec::new(),
                notes: Vec::new(),
                origin: Origin::LucidSyntax,
            };
            panel.update(cx, |panel, cx| panel.apply_diagnostics(&[diagnostic], cx));
            (panel.clone(), panel.read(cx).editor.clone())
        })
        .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!panel.read(cx).overview_marks_shown());

        let long_source = (0..200)
            .map(|line| format!("// line {line}\n"))
            .collect::<String>();
        editor.update(cx, |state, cx| state.set_value(long_source, window, cx));
        window.render_frame(cx);
    })
    .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(panel.read(cx).overview_marks_shown());

        editor.update(cx, |state, cx| {
            state.set_value("module alchitry_top () {}\n", window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!panel.read(cx).overview_marks_shown());
    })
    .unwrap();
}

#[gpui_kit::test]
fn minimaps_render_by_default_scroll_and_persist_minimal_style(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let source_path = directory.0.join("project/source/alchitry_top.luc");
    let source = (0..200)
        .map(|line| format!("// source line {line}\n"))
        .collect::<String>();
    fs::write(&source_path, source).unwrap();
    let settings_path = directory.0.join("gui_settings.json");
    let (window_handle, shell) = workspace(cx);

    let editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.settings_store = SettingsStore::load_from(settings_path.clone());
                open_project_for_ui_test(shell, project_path, window, cx);
                shell
                    .shared
                    .job_output
                    .borrow_mut()
                    .extend((0..200).map(|line| format!("build output line {line}")));
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);
            assert!(window.try_find("editor-minimap").is_some());
            assert!(window.try_find("build-log-minimap").is_some());
            shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let before = editor.read(cx).scroll_y_f64();
        window.click("editor-minimap", cx);
        window.render_frame(cx);
        assert!(
            editor.read(cx).scroll_y_f64() < before,
            "clicking the editor minimap should move the editor viewport"
        );
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-scrollbars", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-editor-scrollbar-minimap")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-build-log-scrollbar-minimap")
                .is_some()
        );
        window.click("settings-editor-scrollbar-minimal", cx);
        window.click("settings-build-log-scrollbar-minimal", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let saved = SettingsStore::load_from(settings_path);
    assert_eq!(saved.settings().editor_scrollbar, ScrollbarStyle::Minimal);
    assert_eq!(
        saved.settings().build_log_scrollbar,
        ScrollbarStyle::Minimal
    );
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("editor-minimap").is_none());
        assert!(window.try_find("build-log-minimap").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn line_wrap_toggles_for_editor_and_build_log_and_persists(cx: &mut TestAppContext) {
    use crate::{
        services::settings::LineWrapTarget,
        workspace::{ToggleBuildLogLineWrap, ToggleEditorLineWrap},
    };

    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let long_comment = "x".repeat(400);
    let top_text = format!(
        "// {long_comment}\nmodule alchitry_top (input clk, output led[8]) {{\n    always {{\n        led = 8b0\n    }}\n}}\n"
    );
    fs::write(&top_path, &top_text).unwrap();
    let (window_handle, shell) = workspace(cx);

    // Whether the end of the first line is laid out on a lower row than its start.
    let wraps = |editor: &Entity<gpui_kit::component::input::EditorState>,
                 end: usize,
                 cx: &mut gpui_kit::App| {
        let state = editor.read(cx);
        let start = state.range_to_bounds(&(0..1)).unwrap();
        let last = state.range_to_bounds(&(end - 1..end));
        last.is_none_or(|last| last.top() > start.top() + px(1.))
    };

    let state = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                *shell.shared.job_output.borrow_mut() = vec![format!("INFO: {long_comment}")];
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);
            let editor = shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone();
            let log = shell.read(cx).output_panel.read(cx).editor.clone();
            let editor_line_end = top_text.find('\n').unwrap();
            let log_line_end = log.read(cx).value().len();

            // Defaults: source code does not wrap, the build log does.
            assert!(
                !shell
                    .read(cx)
                    .settings_store
                    .line_wrap(LineWrapTarget::Editor)
            );
            assert!(
                shell
                    .read(cx)
                    .settings_store
                    .line_wrap(LineWrapTarget::BuildLog)
            );
            assert!(!wraps(&editor, editor_line_end, cx));
            assert!(wraps(&log, log_line_end, cx));

            // Toggling from the editor wraps its lines and stores the preference.
            window.focus(&editor.focus_handle(cx), cx);
            window.dispatch_action(Box::new(ToggleEditorLineWrap), cx);
            (editor, log, editor_line_end, log_line_end)
        })
        .unwrap();
    let (editor, log, editor_line_end, log_line_end) = state;
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            shell
                .read(cx)
                .settings_store
                .line_wrap(LineWrapTarget::Editor)
        );
        assert!(shell.read(cx).shared.editor_line_wrap.get());
        assert!(wraps(&editor, editor_line_end, cx));

        // Toggling from the build log turns its wrapping off independently.
        window.focus(&log.focus_handle(cx), cx);
        window.dispatch_action(Box::new(ToggleBuildLogLineWrap), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            !shell
                .read(cx)
                .settings_store
                .line_wrap(LineWrapTarget::BuildLog)
        );
        assert!(!wraps(&log, log_line_end, cx));
        assert!(wraps(&editor, editor_line_end, cx));
    })
    .unwrap();

    // Reopened editors honor the persisted preference.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let old = shell.read(cx).editor_panels[0].panel.clone();
        let file = old.read(cx).file;
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(old.entity_id(), window, cx);
        });
        window.render_frame(cx);
        let panel = shell
            .update(cx, |shell, cx| shell.open_file(file, window, cx))
            .expect("file reopens");
        assert_ne!(panel.entity_id(), old.entity_id());
        window.render_frame(cx);
        window.render_frame(cx);
        let editor = panel.read(cx).editor.clone();
        assert!(wraps(&editor, top_text.find('\n').unwrap(), cx));
    })
    .unwrap();
}

#[gpui_kit::test]
fn resizing_wrapped_editor_and_build_log_with_minimap_stays_fast(cx: &mut TestAppContext) {
    use crate::workspace::ToggleEditorLineWrap;

    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let mut source =
        String::from("module alchitry_top (input clk, output led[8]) {\n    always {\n");
    for line in 0..1_200 {
        source.push_str(&format!(
            "        // wrapped comment line {line:04} with enough text to wrap across multiple visual rows when resized narrowly\n"
        ));
    }
    source.push_str("        led = 8b0\n    }\n}\n");
    fs::write(&top_path, &source).unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.job_output.borrow_mut() = (0..1_200)
                .map(|line| {
                    format!(
                        "INFO: step {line:04} synthesizing module with a long diagnostic message that wraps across rows"
                    )
                })
                .collect();
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
        window.render_frame(cx);
        let editor = shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&editor.focus_handle(cx), cx);
        window.dispatch_action(Box::new(ToggleEditorLineWrap), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("editor-minimap").is_some());
        assert!(window.try_find("build-log-minimap").is_some());
    })
    .unwrap();

    let measure_resizes = |cx: &mut TestAppContext| {
        #[cfg(not(debug_assertions))]
        let start = std::time::Instant::now();
        for width in [960., 820., 680., 900., 740., 1040.] {
            cx.simulate_window_resize(window_handle.into(), size(px(width), px(720.)));
            cx.update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
            })
            .unwrap();
        }
        #[cfg(not(debug_assertions))]
        {
            let minimap_elapsed = start.elapsed();
            assert!(
                minimap_elapsed < std::time::Duration::from_secs(2),
                "resizing with line-wrap + minimap took too long: {minimap_elapsed:?}"
            );
        }
    };

    measure_resizes(cx);
}

#[gpui_kit::test]
fn scrolling_large_file_with_minimap_stays_fast_and_skips_unrelated_panels(
    cx: &mut TestAppContext,
) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let mut source =
        String::from("module alchitry_top (input clk, output led[8]) {\n    always {\n");
    for line in 0..2_000 {
        source.push_str(&format!(
            "        sig value_{line:04}[8] = 8h{:02X} // comment for line {line:04}\n",
            line & 0xff
        ));
    }
    source.push_str("        led = 8b0\n    }\n}\n");
    fs::write(&top_path, &source).unwrap();

    let (window_handle, shell) = workspace(cx);
    let (editor, project_panel, output_panel) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            let shell_ref = shell.read(cx);
            (
                shell_ref.editor_panels[0].panel.read(cx).editor.clone(),
                shell_ref.project_panel.clone(),
                shell_ref.output_panel.clone(),
            )
        })
        .unwrap();

    // Warm the initial frame and first tiles (without `refresh()`, matching real frames).
    let (project_before, output_before) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            (
                project_panel.read(cx).render_count(),
                output_panel.read(cx).render_count(),
            )
        })
        .unwrap();

    let frames = 60usize;
    #[cfg(not(debug_assertions))]
    let start = std::time::Instant::now();
    for frame in 1..=frames {
        cx.update_window(window_handle.into(), |_, window, cx| {
            editor.update(cx, |state, cx| {
                state.set_scroll_y_f64(-(frame as f64) * 35.0, cx);
            });
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }
    #[cfg(not(debug_assertions))]
    let elapsed = start.elapsed();

    let (project_after, output_after) = cx
        .update_window(window_handle.into(), |_, _, cx| {
            (
                project_panel.read(cx).render_count(),
                output_panel.read(cx).render_count(),
            )
        })
        .unwrap();

    assert_eq!(project_after, project_before);
    assert_eq!(output_after, output_before);
    #[cfg(not(debug_assertions))]
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "60 scroll frames took too long: {elapsed:?}"
    );
}
