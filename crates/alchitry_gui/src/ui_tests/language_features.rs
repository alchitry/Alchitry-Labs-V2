use std::fs;

use alchitry_project::{Language, NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, Focusable, TestAppContext,
    component::ActiveTheme,
    px,
    test::{TestEventExt, TestWindowExt},
};
use lsp_types::{Position, Range, ShowDocumentParams};

use crate::{language, services::project::ProjectSession};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn same_editor_definition_navigation_waits_for_lease_and_rejects_stale_requests(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let (editor, handler, shared, params) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let shared = shell.read(cx).shared.clone();
            let file = shared
                .documents
                .borrow()
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .unwrap()
                .id;
            window.render_frame(cx);
            window.render_frame(cx);
            window.click(format!("project-file-{}", file.0), cx);
            let editor = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == file)
                .unwrap()
                .panel
                .read(cx)
                .editor
                .clone();
            let uri = url::Url::from_file_path(&shared.documents.borrow().get(file).unwrap().path)
                .unwrap()
                .as_str()
                .parse()
                .unwrap();
            let params = ShowDocumentParams {
                uri,
                external: None,
                take_focus: None,
                selection: Some(Range::new(Position::new(0, 7), Position::new(0, 7))),
            };
            let handler = language::show_document_handler(shared.clone(), shell.downgrade());
            editor.update(cx, |_, cx| assert!(handler(&params, window, cx)));
            (editor, handler, shared, params)
        })
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(editor.read(cx).selected_range(), 7..7);
        shared.generation.set(shared.generation.get() + 1);
    });
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |_, cx| assert!(!handler(&params, window, cx)));
    })
    .unwrap();
}

#[gpui_kit::test]
fn typing_requests_signal_completions_for_the_text_that_includes_the_keystroke(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{EntityInputHandler, base::input::CompletionProvider};
    use lsp_types::{CompletionContext, CompletionResponse, CompletionTriggerKind};

    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let top_text = "module child (input child_input, output child_output) {}\nmodule alchitry_top (input clk, input rst_n, output led[8]) {\n    sig counter[8]\n    child my_inst ()\n    always {\n        counter = 0\n        \n        led = counter\n    }\n}\n";
    fs::write(&top_path, top_text).unwrap();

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
    cx.run_until_parked();

    let insert_at = top_text.find("led = counter").unwrap() + "led = ".len();
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.focus_handle(cx).focus(window, cx);
            state.replace_text_in_range(
                Some(insert_at..insert_at + "counter".len()),
                "c",
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();
    let task = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let shared = shell.read(cx).shared.clone();
            let file = shared
                .documents
                .borrow()
                .iter()
                .find(|document| document.path.ends_with("alchitry_top.luc"))
                .unwrap()
                .id;
            let provider = language::WorkspaceLanguageProvider::new(shared, file);
            let text = editor.read(cx).text().clone();
            provider.completions(
                &text,
                insert_at + 1,
                CompletionContext {
                    trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
                    trigger_character: Some("c".to_owned()),
                },
                window,
                cx,
            )
        })
        .unwrap();
    let CompletionResponse::Array(items) = cx.foreground_executor().block_test(task).unwrap()
    else {
        panic!("expected a completion array");
    };
    let direct_labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(direct_labels.contains(&"counter"), "{direct_labels:?}");
    assert!(direct_labels.contains(&"clk"), "{direct_labels:?}");
    cx.run_until_parked();
    let read_menu = cx.update(|cx| {
        let menu = editor.read(cx).completion_menu_state();
        assert!(menu.open, "{menu:?}");
        menu.items
            .iter()
            .map(|item| item.label.clone())
            .collect::<Vec<_>>()
    });
    assert!(
        read_menu.iter().any(|label| label == "counter"),
        "{read_menu:?}"
    );
    assert!(
        read_menu.iter().any(|label| label == "clk"),
        "{read_menu:?}"
    );
    assert!(
        !read_menu.iter().any(|label| label == "led"),
        "{read_menu:?}"
    );

    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(Some(insert_at..insert_at + 1), "my", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let task = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let shared = shell.read(cx).shared.clone();
            let file = shared
                .documents
                .borrow()
                .iter()
                .find(|document| document.path.ends_with("alchitry_top.luc"))
                .unwrap()
                .id;
            let provider = language::WorkspaceLanguageProvider::new(shared, file);
            let text = editor.read(cx).text().clone();
            provider.completions(
                &text,
                insert_at + 2,
                CompletionContext {
                    trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
                    trigger_character: Some("my".to_owned()),
                },
                window,
                cx,
            )
        })
        .unwrap();
    let CompletionResponse::Array(items) = cx.foreground_executor().block_test(task).unwrap()
    else {
        panic!("expected a completion array");
    };
    let direct_labels = items
        .iter()
        .map(|item| item.label.as_str())
        .collect::<Vec<_>>();
    assert!(
        direct_labels.contains(&"my_inst.child_output"),
        "{direct_labels:?}"
    );
    cx.run_until_parked();
    let instance_menu = cx.update(|cx| {
        let menu = editor.read(cx).completion_menu_state();
        assert!(menu.open, "{menu:?}");
        menu.items
            .iter()
            .map(|item| item.label.clone())
            .collect::<Vec<_>>()
    });
    assert!(
        instance_menu
            .iter()
            .any(|label| label == "my_inst.child_output"),
        "{instance_menu:?}"
    );
}

#[test]
fn hover_shows_highlighted_declaration_and_definitions_handle_enums_and_acf() {
    use lsp_types::HoverContents;
    use text_size::TextSize;

    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let top_text = "module alchitry_top (input clk, output led[8]) {\n    enum State { IDLE, RUN }\n    sig my_sig[8]\n    always {\n        my_sig = State.RUN\n        led = my_sig\n    }\n}\n";
    fs::write(&top_path, top_text).unwrap();
    let acf_text = "pin clk C11;\n";
    let acf_path = create_project_file(
        &project_path,
        "constraint/pins.acf",
        NewFileKind::Acf,
        acf_text,
    )
    .unwrap();

    let session = ProjectSession::open(&project_path).unwrap();
    let top_id = session
        .info
        .files
        .iter()
        .find(|f| f.path == top_path)
        .unwrap()
        .id;
    let acf_id = session
        .info
        .files
        .iter()
        .find(|f| f.path == acf_path)
        .unwrap()
        .id;

    let hover_offset = top_text.find("my_sig =").unwrap() + 1;
    let workspace_hover = session
        .analysis
        .hover(top_id, TextSize::from(hover_offset as u32), 0)
        .recv_blocking()
        .unwrap()
        .unwrap()
        .expect("hover on signal");
    let lsp_hover = language::format_hover(top_text, workspace_hover);
    match lsp_hover.contents {
        HoverContents::Markup(markup) => {
            assert_eq!(markup.kind, lsp_types::MarkupKind::Markdown);
            assert_eq!(markup.value, "```lucid\nsig my_sig[8]\n```");
        }
        other => panic!("expected markdown hover, got {other:?}"),
    }
    assert!(
        language::highlight_code_block("lucid", "sig my_sig[8]")
            .iter()
            .any(|(_, style)| style.color.is_some())
    );

    let enum_offset = top_text.find("RUN\n").unwrap() + 1;
    let enum_def = session
        .analysis
        .definition(top_id, TextSize::from(enum_offset as u32), 0)
        .recv_blocking()
        .unwrap()
        .unwrap()
        .expect("enum variant definition");
    assert_eq!(enum_def.path, top_path);
    assert_eq!(
        &enum_def.text
            [u32::from(enum_def.range.start()) as usize..u32::from(enum_def.range.end()) as usize],
        "RUN"
    );

    let acf_port_offset = acf_text.find("clk").unwrap() + 1;
    let acf_port_def = session
        .analysis
        .definition(acf_id, TextSize::from(acf_port_offset as u32), 0)
        .recv_blocking()
        .unwrap()
        .unwrap();
    assert!(acf_port_def.is_some());

    let acf_pin_offset = acf_text.find("C11").unwrap() + 1;
    let acf_pin_def = session
        .analysis
        .definition(acf_id, TextSize::from(acf_pin_offset as u32), 0)
        .recv_blocking()
        .unwrap()
        .unwrap();
    assert!(
        acf_pin_def.is_none(),
        "ACF pin name must not be ctrl+clickable"
    );
}

#[gpui_kit::test]
fn diagnostics_highlight_editor_and_project_tree(cx: &mut TestAppContext) {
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

        let top_id = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .iter()
            .find(|d| d.path == top_path)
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
        assert!(
            editor
                .read(cx)
                .diagnostics()
                .is_some_and(|set| set.is_empty()),
            "expected editor DiagnosticSet to remain empty so tokens are not underlined"
        );
        let text_decorations = panel.read(cx).diagnostic_text_decorations.get_ranges(cx);
        assert!(
            !text_decorations.is_empty(),
            "expected diagnostic text color decorations for broken Lucid file"
        );
        assert!(
            shell
                .read(cx)
                .shared
                .diagnostics
                .borrow()
                .iter()
                .any(|d| d.file == top_id),
            "expected shared diagnostics to include file error for project tree highlighting"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn hover_delay_and_diagnostic_priority_prevent_tooltip_collisions(cx: &mut TestAppContext) {
    use gpui_kit::base::text::TextViewDefaults;
    use lsp_types::HoverContents;

    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let top_text = "module alchitry_top (input clk, output led[8]) {\n    sig my_sig[8] = 8b0 // clean sig\n    sig err_sig[4]\n    sig warn_sig[4]\n    always {\n        my_sig = 8b0\n        led = my_sig\n        err_sig = 4b0\n        warn_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";
    fs::write(&top_path, top_text).unwrap();

    let (window_handle, shell) = workspace(cx);
    // Wait past deferred theme font resolution and verify tooltip syntax highlighter remains installed.
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            TextViewDefaults::global(cx).has_code_block_highlighter(),
            "code block highlighter must survive deferred Theme::change font resolution"
        );
    });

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

    let (decl_sig_point, my_sig_point, err_sig_point, warn_sig_point) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = editor.read(cx);
            assert!(
                state.diagnostics().is_some_and(|set| set.is_empty()),
                "DiagnosticSet must stay empty so errors/warnings do not underline tokens"
            );
            let decl_sig_offset = top_text.find("my_sig[8]").unwrap() + 2;
            let my_sig_offset = top_text.find("my_sig\n").unwrap() + 2;
            let err_sig_offset = top_text.rfind("err_sig =").unwrap() + 2;
            let warn_sig_offset = top_text.find("warn_sig[4]").unwrap() + 2;
            let decorated = panel.read(cx).diagnostic_text_decorations.get_ranges(cx);
            assert!(
                decorated
                    .iter()
                    .any(|range| range.contains(&err_sig_offset)),
                "expected error token to be colored via text decorations: {decorated:?}"
            );
            assert!(
                decorated
                    .iter()
                    .any(|range| range.contains(&warn_sig_offset)),
                "expected warning token to be colored via text decorations: {decorated:?}"
            );
            (
                state
                    .range_to_bounds(&(decl_sig_offset..decl_sig_offset + 1))
                    .unwrap()
                    .center(),
                state
                    .range_to_bounds(&(my_sig_offset..my_sig_offset + 1))
                    .unwrap()
                    .center(),
                state
                    .range_to_bounds(&(err_sig_offset..err_sig_offset + 1))
                    .unwrap()
                    .center(),
                state
                    .range_to_bounds(&(warn_sig_offset..warn_sig_offset + 1))
                    .unwrap()
                    .center(),
            )
        })
        .unwrap();

    let advance_hover = |cx: &mut TestAppContext, millis: u64, include_base_delay: bool| {
        if include_base_delay && millis > 160 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(160));
            cx.run_until_parked();
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(millis - 160));
            cx.run_until_parked();
        } else {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(millis));
            cx.run_until_parked();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.run_until_parked();
    };

    // Hovering a clean signal's declaration site must not open a tooltip.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(decl_sig_point, None, cx);
    })
    .unwrap();
    advance_hover(cx, 800, true);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            panel.read(cx).symbol_hover().is_none(),
            "signal declaration site must not show a hover tooltip"
        );
        assert!(editor.read(cx).diagnostic_popover().is_none());
    })
    .unwrap();

    // Hovering over a clean signal's usage site must wait past 300ms and show cleaned declaration.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(my_sig_point, None, cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            panel.read(cx).symbol_hover().is_none(),
            "hover tooltip appeared too quickly after 300ms"
        );
    })
    .unwrap();

    advance_hover(cx, 450, false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let state = editor.read(cx);
        let popover = panel
            .read(cx)
            .symbol_hover()
            .expect("expected signal hover tooltip after full delay");
        match &popover.hover.contents {
            HoverContents::Markup(markup) => {
                assert_eq!(markup.value, "```lucid\nsig my_sig[8]\n```");
            }
            other => panic!("expected markdown hover, got {other:?}"),
        }
        assert!(state.diagnostic_popover().is_none());
        assert!(
            state.hover_popover().is_none(),
            "the fixed-width toolkit hover popover must stay closed"
        );
        // The tooltip must be no wider than its short declaration content.
        let tooltip = window.find("symbol-hover-popover").bounds();
        assert!(
            tooltip.size.width > px(40.) && tooltip.size.width < px(300.),
            "tooltip should fit its content, got {tooltip:?}"
        );
        assert!(
            tooltip.bottom() <= my_sig_point.y,
            "tooltip should open above the hovered symbol: {tooltip:?}"
        );
        assert_eq!(
            cx.theme().popover.a,
            1.0,
            "tooltip background must be opaque"
        );
    })
    .unwrap();

    // Moving onto an error must NOT pop up immediately; it waits past 300ms, then opens opaque tooltip.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(err_sig_point, None, cx);
        assert!(
            editor.read(cx).diagnostic_popover().is_none(),
            "instant transparent diagnostic_popover must not be used"
        );
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            panel.read(cx).symbol_hover().is_none(),
            "error tooltip should wait longer before popping up"
        );
    })
    .unwrap();

    advance_hover(cx, 500, false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let popover = panel
            .read(cx)
            .symbol_hover()
            .expect("expected error tooltip after hover delay");
        match &popover.hover.contents {
            HoverContents::Markup(markup) => {
                assert!(
                    markup.value.starts_with("**Error:** "),
                    "expected error tooltip, got {}",
                    markup.value
                );
            }
            other => panic!("expected markdown diagnostic hover, got {other:?}"),
        }
        assert!(editor.read(cx).diagnostic_popover().is_none());
    })
    .unwrap();

    // Moving onto a warning must also wait before showing an opaque warning tooltip.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(warn_sig_point, None, cx);
        assert!(editor.read(cx).diagnostic_popover().is_none());
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            panel.read(cx).symbol_hover().is_none(),
            "warning tooltip should wait longer before popping up"
        );
    })
    .unwrap();

    advance_hover(cx, 500, false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let popover = panel
            .read(cx)
            .symbol_hover()
            .expect("expected warning tooltip after hover delay");
        match &popover.hover.contents {
            HoverContents::Markup(markup) => {
                assert!(
                    markup.value.starts_with("**Warning:** "),
                    "expected warning tooltip, got {}",
                    markup.value
                );
            }
            other => panic!("expected markdown diagnostic hover, got {other:?}"),
        }
        assert!(editor.read(cx).diagnostic_popover().is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn parameter_constraints_struct_member_tooltips_definitions_and_stripped_components(
    cx: &mut TestAppContext,
) {
    use lsp_types::HoverContents;
    use text_size::TextSize;

    cx.executor().allow_parking();
    let directory = TestDirectory::new();
    let source_dir = directory.0.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    let globals_path = source_dir.join("globals.luc");
    let top_path = source_dir.join("alchitry_top.luc");
    fs::write(
        &globals_path,
        "global Types {\n    struct packet {\n        valid,\n        data[8]\n    }\n}\n",
    )
    .unwrap();
    let top_source = "module alchitry_top #(\n    DIV = 4 : DIV > 1\n)(\n    input clk,\n    input pkt<Types.packet>,\n    output led[8]\n) {\n    reset_conditioner reset_cond (.clk(clk))\n    always {\n        if (pkt.valid) {\n            led = pkt.data + DIV\n        } else {\n            led = 0\n        }\n    }\n}\n";
    fs::write(&top_path, top_source).unwrap();
    let alp_path = directory.0.join("StructProj.alp");
    fs::write(
        &alp_path,
        serde_json::json!({
            "project": {
                "type": "V1.3",
                "board": "Alchitry Au",
                "projectName": "StructProj",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/globals.luc" }, "top": false },
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
                    { "file": { "type": "Component", "path": "Conditioning/reset_conditioner.luc" }, "top": false }
                ],
                "constraintFiles": []
            }
        })
        .to_string(),
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (top_file, globals_file, component_file, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path, window, cx);
            });
            window.render_frame(cx);
            let docs = shell.read(cx).shared.documents.borrow();
            let top = docs
                .iter()
                .find(|d| d.path.ends_with("alchitry_top.luc"))
                .unwrap()
                .id;
            let globals = docs
                .iter()
                .find(|d| d.path.ends_with("globals.luc"))
                .unwrap()
                .id;
            let comp = docs
                .iter()
                .find(|d| d.path.ends_with("reset_conditioner.luc"))
                .unwrap()
                .id;
            let editor = shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone();
            (top, globals, comp, editor)
        })
        .unwrap();

    // Built-in component header must be stripped, and parameter/struct member hovers must match.
    cx.update(|cx| {
        let shared = &shell.read(cx).shared;
        let docs = shared.documents.borrow();
        let comp_doc = docs.get(component_file).unwrap();
        assert!(!comp_doc.text.contains("\"name\""));
        assert!(!comp_doc.text.contains("**/"));
        assert!(comp_doc.text.starts_with("/****"));
        assert!(comp_doc.text.contains("module reset_conditioner"));

        let session_ref = shared.session.borrow();
        let session = session_ref.as_ref().unwrap();

        let div_offset = top_source.find("+ DIV").unwrap() + 2;
        let div_hover = session
            .analysis
            .hover(top_file, TextSize::from(div_offset as u32), 0)
            .recv_blocking()
            .unwrap()
            .unwrap()
            .expect("parameter hover");
        match language::format_hover(top_source, div_hover).contents {
            HoverContents::Markup(markup) => {
                assert_eq!(markup.value, "```lucid\n#DIV = 4 : DIV > 1\n```");
            }
            other => panic!("expected markdown hover, got {other:?}"),
        }

        let data_offset = top_source.find("pkt.data").unwrap() + 4;
        let data_hover = session
            .analysis
            .hover(top_file, TextSize::from(data_offset as u32), 0)
            .recv_blocking()
            .unwrap()
            .unwrap()
            .expect("struct member hover");
        match language::format_hover(top_source, data_hover).contents {
            HoverContents::Markup(markup) => {
                assert!(markup.value.contains("struct Types.packet"));
                assert!(markup.value.contains("data[8]"));
                assert!(!markup.value.contains("Width:"));
            }
            other => panic!("expected markdown hover, got {other:?}"),
        }
    });

    // Ctrl+click on `pkt.data` inside the rendered editor opens `globals.luc` at the struct declaration.
    let (editor_id, local_offset) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let data_offset = top_source.find("pkt.data").unwrap() + 5;
            let state = editor.read(cx);
            let point = state
                .range_to_bounds(&(data_offset..data_offset + 1))
                .unwrap()
                .center();
            let editor_id = gpui_kit::ElementId::from(("input", editor.entity_id()));
            let origin = window.find(editor_id.clone()).bounds().origin;
            (editor_id, point - origin)
        })
        .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        let modifiers = gpui_kit::Modifiers::secondary_key(cx);
        window.click_with_options(
            editor_id,
            gpui_kit::test::ClickOptions::new()
                .with_offset(local_offset)
                .with_modifiers(modifiers),
            cx,
        );
    })
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(globals_file)
        );
    });
}
