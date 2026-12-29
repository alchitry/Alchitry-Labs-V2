use std::fs;

use gpui_kit::{
    Action, AppContext, Entity, Focusable, MouseButton, TestAppContext, WindowHandle,
    base::Root,
    component::input::EditorState,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};

use crate::{
    panels::EditorTabPanel,
    services::{analysis::AnalysisEvent, project::ProjectSession},
    workspace::{WorkspaceShell, actions::ShowCodeActions},
};

use super::support::{TestDirectory, project, workspace};

const MISSING_CLK_SOURCE: &str = "\
module alchitry_top (input clk, input rst, output led[8]) {
    dff counter[8]
    always {
        counter.d = counter.q + 1
        led = counter.q
    }
}
";

const UNDRIVEN_OUTPUT_SOURCE: &str = "\
module alchitry_top (input clk, output led[8]) {
    always {
    }
}
";

const FSM_CASE_SOURCE: &str = "\
module alchitry_top (input clk, output led[2]) {
    enum State { IDLE, RUN, DONE }
    dff state[$width(State)] (.clk(clk), #INIT(State.IDLE))
    always {
        case (state.q) {
            State.IDLE:
                state.d = State.RUN
        }
        led = state.q
    }
}
";

fn pump_next_analysis_event(
    cx: &mut TestAppContext,
    shell: &Entity<WorkspaceShell>,
    events: &async_channel::Receiver<AnalysisEvent>,
) {
    let target_sequence = cx.update(|cx| {
        shell
            .read(cx)
            .shared
            .session
            .borrow()
            .as_ref()
            .expect("active session")
            .analysis
            .current_sequence()
    });
    cx.run_until_parked();
    while let Ok(mut event) = events.try_recv() {
        let seq = event.sequence;
        cx.update(|cx| {
            event.generation = shell.read(cx).shared.generation.get();
            shell.update(cx, |shell, cx| {
                shell.handle_analysis_event(event, cx);
            });
        });
        cx.run_until_parked();
        if seq >= target_sequence {
            return;
        }
    }
    panic!("expected analysis event after quick fix");
}

type TopFixture = (
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Entity<EditorTabPanel>,
    Entity<EditorState>,
    async_channel::Receiver<AnalysisEvent>,
);

fn open_top_fixture(cx: &mut TestAppContext, source: &str) -> TopFixture {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, source).unwrap();
    let (window_handle, shell) = workspace(cx);
    let (panel, editor, events) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let mut session = ProjectSession::open(project_path).unwrap();
            let events = session.analysis.take_events().unwrap();
            shell.update(cx, |shell, cx| {
                shell.set_session(session, window, cx);
            });
            window.render_frame(cx);
            let panel = shell.read(cx).editor_panels[0].panel.clone();
            let editor = panel.read(cx).editor.clone();
            (panel, editor, events)
        })
        .unwrap();
    (directory, window_handle, shell, panel, editor, events)
}

#[gpui_kit::test]
fn keyboard_shortcut_opens_quick_fix_popover_navigates_and_applies_missing_clk(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, shell, panel, editor, events) =
        open_top_fixture(cx, MISSING_CLK_SOURCE);

    // Ensure initial diagnostic L0411 is present.
    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .shared
                .diagnostics
                .borrow()
                .iter()
                .any(|diag| diag.code == "L0411")
        );
    });

    // Focus the editor, place cursor on `counter`, and press `alt-enter`.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let offset = MISSING_CLK_SOURCE.find("counter[8]").unwrap() + 2;
        editor.update(cx, |state, cx| {
            state.set_selected_range(offset..offset, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("alt-enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let menu = panel
            .read(cx)
            .code_actions_menu()
            .expect("expected code actions popover to open on alt-enter");
        let titles = menu.titles();
        assert!(
            titles.len() >= 2,
            "expected at least 2 code actions, got {titles:?}"
        );
        assert_eq!(titles[0], "Connect missing .clk(clk)");
        assert_eq!(menu.selected_index, 0);
        let _ = window.find("code-actions-popover");

        // Navigate down then back up with arrow keys, then apply with Enter.
        window.press("down", cx);
        assert_eq!(
            panel.read(cx).code_actions_menu().unwrap().selected_index,
            1
        );
        window.press("up", cx);
        assert_eq!(
            panel.read(cx).code_actions_menu().unwrap().selected_index,
            0
        );
        window.press("enter", cx);
        window.render_frame(cx);
    })
    .unwrap();

    // Popover should close, buffer should have `.clk(clk)`, and L0411 should clear.
    cx.update(|cx| {
        assert!(panel.read(cx).code_actions_menu().is_none());
        let text = editor.read(cx).value().to_string();
        assert!(
            text.contains("dff counter[8] (.clk(clk))"),
            "expected quick fix edit in buffer:\n{text}"
        );
    });

    pump_next_analysis_event(cx, &shell, &events);
    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .shared
                .diagnostics
                .borrow()
                .iter()
                .all(|diag| diag.code != "L0411"),
            "expected L0411 diagnostic to disappear after applying quick fix: {:?}",
            shell.read(cx).shared.diagnostics.borrow()
        );
    });
}

#[gpui_kit::test]
fn escape_dismisses_code_actions_popover_without_modifying_buffer(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell, panel, editor, _events) =
        open_top_fixture(cx, MISSING_CLK_SOURCE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let offset = MISSING_CLK_SOURCE.find("counter[8]").unwrap() + 2;
        editor.update(cx, |state, cx| {
            state.set_selected_range(offset..offset, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.dispatch_action(ShowCodeActions.boxed_clone(), cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let _ = window.find("code-actions-popover");
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update(|cx| {
        assert!(
            panel.read(cx).code_actions_menu().is_none(),
            "expected Escape to dismiss code actions popover"
        );
        assert_eq!(editor.read(cx).value().to_string(), MISSING_CLK_SOURCE);
    });
}

#[gpui_kit::test]
fn diagnostic_hover_popover_exposes_quick_fix_button_and_resolves_error(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, panel, editor, events) =
        open_top_fixture(cx, UNDRIVEN_OUTPUT_SOURCE);

    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .shared
                .diagnostics
                .borrow()
                .iter()
                .any(|diag| diag.code == "L0502")
        );
    });

    let led_point = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let led_offset = UNDRIVEN_OUTPUT_SOURCE.find("led[8]").unwrap() + 1;
            editor
                .read(cx)
                .range_to_bounds(&(led_offset..led_offset + 1))
                .unwrap()
                .center()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(led_point, None, cx);
    })
    .unwrap();

    cx.executor()
        .advance_clock(std::time::Duration::from_millis(600));
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let hover = panel
            .read(cx)
            .symbol_hover()
            .expect("expected diagnostic hover popover");
        assert!(
            hover.markdown().starts_with("**Error:** "),
            "expected error diagnostic hover, got: {}",
            hover.markdown()
        );
        assert!(
            !hover.quick_fixes.is_empty(),
            "expected diagnostic hover to include quick fixes"
        );
        assert_eq!(
            hover.quick_fixes[0].title,
            "Assign default value (0) to 'led'"
        );
        window.click(("hover-quick-fix", 0usize), cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update(|cx| {
        assert!(panel.read(cx).symbol_hover().is_none());
        let text = editor.read(cx).value().to_string();
        assert!(
            text.contains("led = 0\n"),
            "expected hover quick fix to assign default value without optional semicolon:\n{text}"
        );
        assert!(
            !text.contains("led = 0;"),
            "expected hover quick fix not to insert an optional semicolon:\n{text}"
        );
    });

    pump_next_analysis_event(cx, &shell, &events);
    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .shared
                .diagnostics
                .borrow()
                .iter()
                .all(|diag| diag.code != "L0502"),
            "expected L0502 diagnostic to disappear after hover quick fix"
        );
    });
}

#[gpui_kit::test]
fn gutter_has_no_code_actions_button_and_shortcut_inserts_fsm_branches(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell, panel, editor, _events) =
        open_top_fixture(cx, FSM_CASE_SOURCE);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let offset = FSM_CASE_SOURCE.find("case (state.q)").unwrap() + 2;
        editor.update(cx, |state, cx| {
            state.set_selected_range(offset..offset, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        assert!(
            window.try_find("code-actions-lightbulb").is_none(),
            "gutter button for code actions must not be rendered"
        );
        window.press("alt-enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let menu = panel.read(cx).code_actions_menu().unwrap();
        let titles = menu.titles();
        assert!(
            titles
                .iter()
                .any(|title| title == "Add missing FSM/enum case branches"),
            "expected FSM case branch action, got: {titles:?}"
        );
        window.click(("code-action-item", 0usize), cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update(|cx| {
        let text = editor.read(cx).value().to_string();
        assert!(text.contains("State.RUN:"), "{text}");
        assert!(text.contains("State.DONE:"), "{text}");
        assert!(
            lucid_syntax::parse(&text).errors().is_empty(),
            "generated case branches must parse cleanly:\n{text}"
        );
    });
}

#[gpui_kit::test]
fn right_click_menu_has_single_code_actions_entry_and_opens_popover(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell, panel, editor, _events) =
        open_top_fixture(cx, MISSING_CLK_SOURCE);

    let counter_point = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let offset = MISSING_CLK_SOURCE.find("counter[8]").unwrap() + 2;
            editor.update(cx, |state, cx| {
                state.set_selected_range(offset..offset, cx);
            });
            let focus = editor.focus_handle(cx);
            window.focus(&focus, cx);
            window.render_frame(cx);
            editor
                .read(cx)
                .range_to_bounds(&(offset..offset + 1))
                .unwrap()
                .center()
        })
        .unwrap();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(counter_point, None, cx);
            window.pointer_down(counter_point, MouseButton::Right, cx);
            window.pointer_up(counter_point, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window
                    .try_find_by_label("Quick Fix / Code Actions…")
                    .is_none(),
                "expected redundant Quick Fix / Code Actions… entry to be absent"
            );
            let show_code_actions = window.find_by_label("Show Code Actions");
            window.click(show_code_actions.path().last().unwrap().clone(), cx);
        })
        .unwrap();
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = counter_point;
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.dispatch_action(gpui_kit::base::input::ToggleCodeActions.boxed_clone(), cx);
        })
        .unwrap();
    }

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let menu = panel
            .read(cx)
            .code_actions_menu()
            .expect("expected code actions popover to open from right-click menu");
        assert_eq!(menu.titles()[0], "Connect missing .clk(clk)");
        let _ = window.find("code-actions-popover");
    })
    .unwrap();
}

const RENAME_FIXTURE_SOURCE: &str = "\
module helper (input din, output dout) {
    always {
        dout = din
    }
}
module alchitry_top (input clk, output led[8]) {
    sig count[8]
    helper inst1 (.din(count[0]))
    always {
        count = 8b0
        led = count + inst1.dout
    }
}
";

#[gpui_kit::test]
fn rename_symbol_works_from_signal_usage_module_instance_and_port_sites(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell, panel, editor, _events) =
        open_top_fixture(cx, RENAME_FIXTURE_SOURCE);

    // 1. Rename signal `count` from a usage site (`led = count + ...`) using Shift+F6.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let offset = RENAME_FIXTURE_SOURCE.find("led = count").unwrap() + "led = ".len() + 2;
        editor.update(cx, |state, cx| {
            state.set_selected_range(offset..offset, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("shift-f6", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let session = panel.read(cx).rename_session().unwrap();
        assert_eq!(session.target.current_name, "count");
        assert_eq!(session.target.kind_label, "signal");
        assert_eq!(session.target.occurrence_count, 4);
        let _ = window.find("rename-symbol-popover");

        // Reject invalid identifier inline without closing popover.
        let rename_input = panel.read(cx).rename_input.clone();
        rename_input.update(cx, |input, cx| {
            input.set_value("always", window, cx);
        });
        window.press("enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    // Enter valid identifier and submit.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let _ = window.find("rename-symbol-error");
        let rename_input = panel.read(cx).rename_input.clone();
        rename_input.update(cx, |input, cx| {
            input.set_value("total", window, cx);
        });
        window.press("enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update(|cx| {
        let text = editor.read(cx).value().to_string();
        assert!(!text.contains("count"), "{text}");
        assert!(text.contains("sig total[8]"), "{text}");
        assert!(text.contains(".din(total[0])"), "{text}");
        assert!(text.contains("total = 8b0"), "{text}");
        assert!(text.contains("led = total + inst1.dout"), "{text}");
    });

    // 2. Rename module instance `inst1` from its member usage (`inst1.dout`) via Alt+Enter.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let text = editor.read(cx).value().to_string();
        let offset = text.find("inst1.dout").unwrap() + 2;
        editor.update(cx, |state, cx| {
            state.set_selected_range(offset..offset, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("alt-enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let menu = panel.read(cx).code_actions_menu().unwrap();
        let rename_idx = menu
            .titles()
            .iter()
            .position(|title| title == "Rename module instance 'inst1'…")
            .expect("expected Rename module instance action in Alt+Enter menu");
        window.click(("code-action-item", rename_idx), cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let session = panel
            .read(cx)
            .rename_session()
            .expect("expected rename popover for module instance");
        assert_eq!(session.target.current_name, "inst1");
        assert_eq!(session.target.kind_label, "module instance");
        let rename_input = panel.read(cx).rename_input.clone();
        rename_input.update(cx, |input, cx| {
            input.set_value("u_helper", window, cx);
        });
        let pop_bounds = window.find("rename-symbol-popover").bounds();
        let btn_bounds = window.find("rename-symbol-submit").bounds();
        assert!(
            btn_bounds.right() <= pop_bounds.right(),
            "Rename submit button must stay inside popover bounds: btn={btn_bounds:?}, pop={pop_bounds:?}"
        );
        window.click("rename-symbol-submit", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update(|cx| {
        let text = editor.read(cx).value().to_string();
        assert!(!text.contains("inst1"), "{text}");
        assert!(text.contains("helper u_helper (.din(total[0]))"), "{text}");
        assert!(text.contains("led = total + u_helper.dout"), "{text}");
    });

    // 3. Rename port `dout` from its instance member usage (`u_helper.dout`) via Shift+F6.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let text = editor.read(cx).value().to_string();
        let offset = text.find("u_helper.dout").unwrap() + "u_helper.".len() + 1;
        editor.update(cx, |state, cx| {
            state.set_selected_range(offset..offset, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("shift-f6", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let session = panel.read(cx).rename_session().unwrap();
        assert_eq!(session.target.current_name, "dout");
        assert_eq!(session.target.kind_label, "port");
        assert_eq!(session.target.occurrence_count, 3);
        let rename_input = panel.read(cx).rename_input.clone();
        rename_input.update(cx, |input, cx| {
            input.set_value("data_out", window, cx);
        });
        window.press("enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update(|cx| {
        let text = editor.read(cx).value().to_string();
        assert!(!text.contains("dout"), "{text}");
        assert!(text.contains("output data_out"), "{text}");
        assert!(text.contains("data_out = din"), "{text}");
        assert!(text.contains("led = total + u_helper.data_out"), "{text}");
        assert!(
            lucid_syntax::parse(&text).errors().is_empty(),
            "renamed buffer must parse cleanly:\n{text}"
        );
    });
}

#[gpui_kit::test]
fn quick_fix_undo_redo_keeps_caret_and_scroll_near_edit_site(cx: &mut TestAppContext) {
    let mut source = String::from(
        "\
module child (input clk, output used, output unused_out) {
    always {
        used = clk
        unused_out = 0
    }
}
module alchitry_top (input clk, output led) {
    child u_child (.clk(clk))
    always {
        led = u_child.used
    }
}
",
    );
    for i in 0..80 {
        source.push_str(&format!("// filler line {i}\n"));
    }

    let (_directory, window_handle, _shell, panel, editor, _events) = open_top_fixture(cx, &source);

    let inst_offset = source.find("u_child (.clk").unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(inst_offset..inst_offset, cx);
            state.set_scroll_y_f64(0.0, cx);
        });
        let focus = editor.focus_handle(cx);
        window.focus(&focus, cx);
        window.render_frame(cx);
        window.press("alt-enter", cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let menu = panel
            .read(cx)
            .code_actions_menu()
            .expect("expected code actions popover for unused output");
        let idx = menu
            .titles()
            .iter()
            .position(|title| title == "Add #[allow(unconnected(unused_out))]")
            .expect("expected Add #[allow(unconnected(unused_out))] action");
        window.click(("code-action-item", idx), cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let state = editor.read(cx);
        let text = state.value().to_string();
        assert!(
            text.contains("#[allow(unconnected(unused_out))]\n    child u_child"),
            "{text}"
        );
        let applied_cursor = state.cursor();
        assert!(
            applied_cursor < text.len() / 2,
            "caret should stay near edit after quick fix, got {applied_cursor} / {}",
            text.len()
        );

        let undo_key = if cfg!(target_os = "macos") {
            "cmd-z"
        } else {
            "ctrl-z"
        };
        let redo_key = if cfg!(target_os = "macos") {
            "cmd-shift-z"
        } else {
            "ctrl-shift-z"
        };

        // Undo removes only the annotation and restores the caret near the instance.
        window.press(undo_key, cx);
        window.render_frame(cx);
        let after_undo_text = editor.read(cx).value().to_string();
        assert_eq!(after_undo_text, source);
        let undo_cursor = editor.read(cx).cursor();
        assert_eq!(undo_cursor, inst_offset);

        // Redo re-inserts only the annotation and keeps caret & scroll near the edit (not EOF).
        window.press(redo_key, cx);
        window.render_frame(cx);
        let state = editor.read(cx);
        let after_redo_text = state.value().to_string();
        assert!(
            after_redo_text.contains("#[allow(unconnected(unused_out))]\n    child u_child"),
            "{after_redo_text}"
        );
        let redo_cursor = state.cursor();
        let inst_after = after_redo_text.find("child u_child").unwrap();
        assert!(
            redo_cursor <= inst_after + 20,
            "redo must keep caret near inserted annotation (<= {}), got {redo_cursor} (EOF is {})",
            inst_after + 20,
            after_redo_text.len()
        );
        let redo_scroll_y = state.scroll_y_f64();
        assert!(
            redo_scroll_y.abs() < 50.0,
            "redo must not scroll to end of file, got scroll_y={redo_scroll_y}"
        );
    })
    .unwrap();
}
