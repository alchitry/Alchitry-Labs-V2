use std::fs;

use alchitry_diagnostics::FileId;
use alchitry_project::Language;
use gpui_kit::{
    AppContext, Entity, Focusable, TestAppContext, WindowHandle,
    base::{Root, text::TextViewDefaults},
    component::{ActiveTheme, input::EditorState},
    px,
    test::{TestEventExt, TestWindowExt},
};
use lsp_types::{HoverContents, Position, Range, ShowDocumentParams};
use text_size::TextSize;

use crate::{language, panels::EditorTabPanel, workspace::WorkspaceShell};

use super::support::{TestDirectory, double_click, open_project_for_ui_test, project, workspace};

const HOVER_FIXTURE_SOURCE: &str = "module alchitry_top (input clk, output led[8]) {\n    sig my_sig[8] = 8b0 // clean sig\n    sig err_sig[4]\n    sig warn_sig[4]\n    always {\n        my_sig = 8b0\n        led = my_sig\n        err_sig = 4b0\n        warn_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";

const STRUCT_COMPONENT_TOP_SOURCE: &str = "module alchitry_top #(\n    DIV = 4 : DIV > 1\n)(\n    input clk,\n    input pkt<Types.packet>,\n    output led[8]\n) {\n    reset_conditioner reset_cond (.clk(clk))\n    always {\n        if (pkt.valid) {\n            led = pkt.data + DIV\n        } else {\n            led = 0\n        }\n    }\n}\n";

fn advance_hover(cx: &mut TestAppContext, millis: u64, include_base_delay: bool) {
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
}

fn open_hover_fixture(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    WindowHandle<Root>,
    Entity<EditorTabPanel>,
    Entity<EditorState>,
) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, HOVER_FIXTURE_SOURCE).unwrap();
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
    (directory, window_handle, panel, editor)
}

fn open_struct_component_project(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    FileId,
    FileId,
    FileId,
    Entity<EditorState>,
) {
    let directory = TestDirectory::new();
    let source_dir = directory.0.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(
        source_dir.join("globals.luc"),
        "global Types {\n    struct packet {\n        valid,\n        data[8]\n    }\n}\n",
    )
    .unwrap();
    fs::write(
        source_dir.join("alchitry_top.luc"),
        STRUCT_COMPONENT_TOP_SOURCE,
    )
    .unwrap();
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
    (
        directory,
        window_handle,
        shell,
        top_file,
        globals_file,
        component_file,
        editor,
    )
}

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
            double_click(window, format!("project-file-{}", file.0), cx);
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
fn tooltip_code_block_highlighter_survives_deferred_theme_change(cx: &mut TestAppContext) {
    let _ = workspace(cx);
    // Wait past deferred theme font resolution and verify tooltip syntax highlighter remains installed.
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            TextViewDefaults::global(cx).has_code_block_highlighter(),
            "code block highlighter must survive deferred Theme::change font resolution"
        );
    });
}

#[gpui_kit::test]
fn hover_suppresses_declaration_site_and_delays_usage_tooltip(cx: &mut TestAppContext) {
    let (_directory, window_handle, panel, editor) = open_hover_fixture(cx);

    let (decl_sig_point, my_sig_point) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = editor.read(cx);
            let decl_sig_offset = HOVER_FIXTURE_SOURCE.find("my_sig[8]").unwrap() + 2;
            let my_sig_offset = HOVER_FIXTURE_SOURCE.find("my_sig\n").unwrap() + 2;
            (
                state
                    .range_to_bounds(&(decl_sig_offset..decl_sig_offset + 1))
                    .unwrap()
                    .center(),
                state
                    .range_to_bounds(&(my_sig_offset..my_sig_offset + 1))
                    .unwrap()
                    .center(),
            )
        })
        .unwrap();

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

    advance_hover(cx, 550, false);
    cx.run_until_parked();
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
}

#[gpui_kit::test]
fn diagnostic_hover_delays_and_shows_error_and_warning_tooltips(cx: &mut TestAppContext) {
    let (_directory, window_handle, panel, editor) = open_hover_fixture(cx);

    let (err_sig_point, warn_sig_point) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = editor.read(cx);
            assert!(
                state.diagnostics().is_some_and(|set| set.is_empty()),
                "DiagnosticSet must stay empty so errors/warnings do not underline tokens"
            );
            let err_sig_offset = HOVER_FIXTURE_SOURCE.rfind("err_sig =").unwrap() + 2;
            let warn_sig_offset = HOVER_FIXTURE_SOURCE.find("warn_sig[4]").unwrap() + 2;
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
    cx.run_until_parked();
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
    cx.run_until_parked();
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
fn builtin_component_document_strips_metadata_header(cx: &mut TestAppContext) {
    let (_directory, _window_handle, shell, _top_file, _globals_file, component_file, _editor) =
        open_struct_component_project(cx);

    cx.update(|cx| {
        let docs = shell.read(cx).shared.documents.borrow();
        let comp_doc = docs.get(component_file).unwrap();
        assert!(!comp_doc.text.contains("\"name\""));
        assert!(!comp_doc.text.contains("**/"));
        assert!(comp_doc.text.starts_with("/****"));
        assert!(comp_doc.text.contains("module reset_conditioner"));
    });
}

#[gpui_kit::test]
fn hover_formats_parameter_constraints_and_struct_members(cx: &mut TestAppContext) {
    let (_directory, _window_handle, shell, top_file, _globals_file, _component_file, _editor) =
        open_struct_component_project(cx);

    let (div_receiver, data_receiver) = cx.update(|cx| {
        let shared = &shell.read(cx).shared;
        let session_ref = shared.session.borrow();
        let session = session_ref.as_ref().unwrap();

        let div_offset = STRUCT_COMPONENT_TOP_SOURCE.find("+ DIV").unwrap() + 2;
        let div_receiver = session
            .analysis
            .hover(top_file, TextSize::from(div_offset as u32), 0);

        let data_offset = STRUCT_COMPONENT_TOP_SOURCE.find("pkt.data").unwrap() + 4;
        let data_receiver = session
            .analysis
            .hover(top_file, TextSize::from(data_offset as u32), 0);
        (div_receiver, data_receiver)
    });
    cx.run_until_parked();

    let div_hover = div_receiver
        .try_recv()
        .unwrap()
        .unwrap()
        .expect("parameter hover");
    match language::format_hover(STRUCT_COMPONENT_TOP_SOURCE, div_hover).contents {
        HoverContents::Markup(markup) => {
            assert_eq!(markup.value, "```lucid\n#DIV = 4 : DIV > 1\n```");
        }
        other => panic!("expected markdown hover, got {other:?}"),
    }

    let data_hover = data_receiver
        .try_recv()
        .unwrap()
        .unwrap()
        .expect("struct member hover");
    match language::format_hover(STRUCT_COMPONENT_TOP_SOURCE, data_hover).contents {
        HoverContents::Markup(markup) => {
            assert!(markup.value.contains("struct Types.packet"));
            assert!(markup.value.contains("data[8]"));
            assert!(!markup.value.contains("Width:"));
        }
        other => panic!("expected markdown hover, got {other:?}"),
    }
}

#[gpui_kit::test]
fn ctrl_click_on_struct_member_navigates_to_declaration_file(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell, _top_file, globals_file, _component_file, editor) =
        open_struct_component_project(cx);

    // Ctrl+click on `pkt.data` inside the rendered editor opens `globals.luc` at the struct declaration.
    let (editor_id, local_offset) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let data_offset = STRUCT_COMPONENT_TOP_SOURCE.find("pkt.data").unwrap() + 5;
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
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(globals_file)
        );
    });
}

const SYMBOL_HIGHLIGHT_SOURCE: &str = "module helper (input din, output dout) {\n    always { dout = din }\n}\nmodule alchitry_top (input clk, output led[8]) {\n    sig counter[8]\n    helper inst1 (.din(clk))\n    helper inst2 (.din(inst1.dout))\n    always {\n        counter = 8b0\n        led = counter + inst2.dout\n    }\n}\n";

#[gpui_kit::test]
fn caret_on_signal_or_module_subtly_highlights_all_same_file_uses(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, SYMBOL_HIGHLIGHT_SOURCE).unwrap();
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

    let highlighted_texts = |cx: &mut gpui_kit::App| -> Vec<String> {
        let text = editor.read(cx).value().to_string();
        panel
            .read(cx)
            .symbol_highlight_ranges(cx)
            .into_iter()
            .map(|range| text[range].to_owned())
            .collect()
    };

    // Placing the caret inside a signal highlights its declaration and all uses.
    let counter_use = SYMBOL_HIGHLIGHT_SOURCE.find("counter = 8b0").unwrap() + 3;
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(counter_use..counter_use, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(highlighted_texts(cx), vec!["counter", "counter", "counter"]);
    });

    // Placing the caret right at the end boundary of the signal still highlights all uses.
    let counter_end = SYMBOL_HIGHLIGHT_SOURCE.find("counter = 8b0").unwrap() + "counter".len();
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(counter_end..counter_end, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(highlighted_texts(cx), vec!["counter", "counter", "counter"]);
    });

    // Moving the caret onto a module name highlights its declaration and all instantiations.
    let helper_inst = SYMBOL_HIGHLIGHT_SOURCE.find("helper inst1").unwrap() + 2;
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(helper_inst..helper_inst, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(highlighted_texts(cx), vec!["helper", "helper", "helper"]);
    });

    // Moving the caret onto a module instance highlights its declaration and member uses.
    let inst1_use = SYMBOL_HIGHLIGHT_SOURCE.find("inst1.dout").unwrap() + 1;
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(inst1_use..inst1_use, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(highlighted_texts(cx), vec!["inst1", "inst1"]);
    });

    // Selecting a single identifier keeps its highlights, while a multi-token selection clears them.
    let counter_start = SYMBOL_HIGHLIGHT_SOURCE.find("counter = 8b0").unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(counter_start..counter_end, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(highlighted_texts(cx), vec!["counter", "counter", "counter"]);
    });
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(counter_start..(counter_end + 4), cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            panel.read(cx).symbol_highlight_ranges(cx).is_empty(),
            "multi-token selection must clear symbol highlights"
        );
    });

    // Moving the caret onto a keyword or whitespace clears highlights.
    let always_offset = SYMBOL_HIGHLIGHT_SOURCE.find("always {").unwrap() + 2;
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.set_selected_range(always_offset..always_offset, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            panel.read(cx).symbol_highlight_ranges(cx).is_empty(),
            "keyword must not produce symbol highlights"
        );
    });

    // Editing the buffer updates symbol highlights for the new revision.
    let insert_at = SYMBOL_HIGHLIGHT_SOURCE.find("led = counter").unwrap() + "led = counter".len();
    cx.update_window(window_handle.into(), |_, window, cx| {
        use gpui_kit::EntityInputHandler as _;
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(Some(insert_at..insert_at), " + counter", window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(
            highlighted_texts(cx),
            vec!["counter", "counter", "counter", "counter"]
        );
    });
}

#[gpui_kit::test]
fn go_to_definition_opens_component_with_spaces_in_path(cx: &mut TestAppContext) {
    use gpui_kit::base::input::GoToDefinition;

    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let top_text = "module alchitry_top (input clk, input rst_n, output led[8]) {\n    wave my_wave(.clk(clk), .rst(~rst_n))\n    always {\n        led = my_wave.out\n    }\n}\n";
    fs::write(&top_path, top_text).unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell
                .add_library_components(&["LED Effects/wave.luc".to_owned()], window, cx)
                .unwrap();
        });
        window.render_frame(cx);
        let editor = shell.read(cx).editor_panels[0]
            .panel
            .read(cx)
            .editor
            .clone();
        let wave_offset = top_text.find("wave my_wave").unwrap() + 1;
        editor.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(wave_offset..wave_offset, cx);
        });
        window.render_frame(cx);
        window.dispatch_action(Box::new(GoToDefinition), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let shared = shell.read(cx).shared.clone();
        let active_id = (*shared.active_file.borrow()).expect("active file after GoToDefinition");
        let active_path = shared
            .documents
            .borrow()
            .get(active_id)
            .expect("active document")
            .path
            .to_string_lossy()
            .into_owned();
        assert_eq!(active_path, "alchitry-component:/LED Effects/wave.luc");
    });
}
