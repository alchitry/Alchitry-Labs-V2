use std::{fs, time::Duration};

use alchitry_diagnostics::FileId;
use gpui_kit::{
    AppContext, Axis, Entity, Focusable, TestAppContext, WindowHandle,
    base::Root,
    component::dock::{DockPlacement, PanelId},
    test::TestWindowExt,
};

use crate::{
    panels::sv_preview::{SvPreviewPanel, SvPreviewStatus},
    workspace::{WorkspaceShell, actions::PreviewGeneratedSystemVerilog},
};

use super::support::{TestDirectory, has_split_axis, open_project_for_ui_test, workspace};

fn wait_until(
    cx: &mut TestAppContext,
    window_handle: WindowHandle<Root>,
    timeout: Duration,
    mut condition: impl FnMut(&mut gpui_kit::App) -> bool,
) {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        let _ = cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
        });
        if cx.update(&mut condition) {
            return;
        }
        if std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

type TestProjectFixture = (
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Vec<(String, FileId)>,
);

fn open_custom_lucid_project(
    cx: &mut TestAppContext,
    files: &[(&str, &str, bool)],
) -> TestProjectFixture {
    cx.executor().allow_parking();
    let directory = TestDirectory::new();
    let mut source_entries = Vec::new();
    let mut constraint_entries = Vec::new();
    for (rel_path, contents, is_top) in files {
        let full_path = directory.0.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full_path, contents).unwrap();
        if rel_path.ends_with(".acf") {
            constraint_entries.push(serde_json::json!({
                "file": { "type": "DiskFile", "path": rel_path }
            }));
        } else {
            source_entries.push(serde_json::json!({
                "file": { "type": "DiskFile", "path": rel_path },
                "top": is_top
            }));
        }
    }

    let alp_path = directory.0.join("SvPreviewProj.alp");
    fs::write(
        &alp_path,
        serde_json::json!({
            "project": {
                "type": "V1.3",
                "board": "Alchitry Au",
                "projectName": "SvPreviewProj",
                "sourceFiles": source_entries,
                "constraintFiles": constraint_entries
            }
        })
        .to_string(),
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let ids = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path, window, cx);
            });
            window.render_frame(cx);
            let docs = shell.read(cx).shared.documents.borrow();
            files
                .iter()
                .map(|(rel_path, _, _)| {
                    let id = docs
                        .iter()
                        .find(|doc| doc.path.ends_with(rel_path))
                        .unwrap()
                        .id;
                    ((*rel_path).to_owned(), id)
                })
                .collect::<Vec<_>>()
        })
        .unwrap();

    (directory, window_handle, shell, ids)
}

fn sv_panel_text(panel: &Entity<SvPreviewPanel>, cx: &mut TestAppContext) -> String {
    cx.update(|cx| panel.read(cx).editor.read(cx).value().to_string())
}

#[gpui_kit::test]
fn sv_preview_opens_in_right_split_focuses_existing_and_copies_sv(cx: &mut TestAppContext) {
    let top_src = "\
module alchitry_top (input clk, output led[8]) {
    always {
        led = 8hAA
    }
}
";
    let (_dir, window_handle, shell, ids) =
        open_custom_lucid_project(cx, &[("source/alchitry_top.luc", top_src, true)]);
    let top_id = ids[0].1;

    let editor_panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let editor_panel = shell.read(cx).editor_panels[0].panel.clone();
            window.focus(&editor_panel.read(cx).editor.focus_handle(cx), cx);
            window.render_frame(cx);
            window.dispatch_action(Box::new(PreviewGeneratedSystemVerilog), cx);
            editor_panel
        })
        .unwrap();
    cx.run_until_parked();

    let sv_panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(shell.read(cx).sv_preview_panels.len(), 1);
            let sv_panel = shell.read(cx).sv_preview_panels[0].clone();
            assert_eq!(sv_panel.read(cx).source_file, Some(top_id));

            let area = shell.read(cx).dock_area.read(cx);
            let tree = area.layout(DockPlacement::Center).unwrap();
            assert!(
                has_split_axis(
                    tree.root(),
                    Axis::Horizontal,
                    &[
                        PanelId::from(editor_panel.entity_id()),
                        PanelId::from(sv_panel.entity_id()),
                    ],
                ),
                "SV preview should open in a horizontal split next to the Lucid editor"
            );

            // Triggering the action again should focus the existing panel rather than duplicate it.
            window.dispatch_action(Box::new(PreviewGeneratedSystemVerilog), cx);
            sv_panel
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(shell.read(cx).sv_preview_panels.len(), 1);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
    });
    assert_eq!(
        cx.update(|cx| sv_panel.read(cx).status),
        SvPreviewStatus::UpToDate
    );

    let generated = sv_panel_text(&sv_panel, cx);
    assert!(
        generated.contains("module alchitry_top"),
        "expected translated module in SV preview, got:\n{generated}"
    );
    assert!(
        generated.contains("8'hAA") || generated.contains("8'b10101010"),
        "expected 8hAA literal in SV preview, got:\n{generated}"
    );

    // Clicking "Copy SV" copies the generated SystemVerilog to the clipboard.
    // The single-row header scrolls horizontally when the split pane is narrower than its content.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(window.try_find("sv-preview-header").is_some());
        assert!(window.try_find("sv-preview-status").is_some());
        assert!(window.try_find("sv-preview-error-banner").is_none());
        let header_scroll = sv_panel.read(cx).header_scroll.scroll_handle().clone();
        let max_x = header_scroll.max_offset().x;
        if max_x > gpui_kit::px(0.0) {
            header_scroll.set_offset(gpui_kit::point(-max_x, gpui_kit::px(0.0)));
            window.render_frame(cx);
        }
        window.click("sv-preview-copy", cx);
        window.render_frame(cx);
    })
    .unwrap();

    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    assert_eq!(copied, generated);
}

#[gpui_kit::test]
fn sv_preview_live_updates_on_lucid_edit(cx: &mut TestAppContext) {
    let top_src = "\
module alchitry_top (input clk, output led[8]) {
    always {
        led = 8hAA
    }
}
";
    let (_dir, window_handle, shell, _) =
        open_custom_lucid_project(cx, &[("source/alchitry_top.luc", top_src, true)]);

    let (editor_state, sv_panel) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let editor_state = shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone();
            let sv_panel = shell
                .update(cx, |shell, cx| shell.open_sv_preview(window, cx))
                .unwrap();
            window.render_frame(cx);
            (editor_state, sv_panel)
        })
        .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
    });
    let initial_sv = sv_panel_text(&sv_panel, cx);
    assert!(
        initial_sv.contains("8'hAA") || initial_sv.contains("8'b10101010"),
        "expected initial SV to contain 8hAA/8'b10101010, got:\n{initial_sv}"
    );

    // Edit the Lucid document directly through the editor state.
    let updated_src = "\
module alchitry_top (input clk, output led[8]) {
    always {
        led = 8h55
    }
}
";
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor_state.update(cx, |state, cx| {
            state.replace_all(updated_src.to_owned(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        let panel = sv_panel.read(cx);
        let text = panel.editor.read(cx).value();
        panel.status == SvPreviewStatus::UpToDate
            && (text.contains("8'h55") || text.contains("8'b01010101"))
    });

    let updated_sv = sv_panel_text(&sv_panel, cx);
    assert!(
        updated_sv.contains("8'h55") || updated_sv.contains("8'b01010101"),
        "expected live-updated SV to contain 8h55/8'b01010101, got:\n{updated_sv}"
    );
    assert!(
        !updated_sv.contains("8'hAA") && !updated_sv.contains("8'b10101010"),
        "old literal should be replaced in live SV preview:\n{updated_sv}"
    );
}

#[gpui_kit::test]
fn sv_preview_follows_active_lucid_file_and_respects_pin_toggle(cx: &mut TestAppContext) {
    let top_src = "\
module alchitry_top (input clk, output led[8]) {
    always { led = 8h11 }
}
";
    let helper_src = "\
module helper (input a, output b) {
    always { b = ~a }
}
";
    let acf_src = "pin clk P1\n";

    let (_dir, window_handle, shell, ids) = open_custom_lucid_project(
        cx,
        &[
            ("source/alchitry_top.luc", top_src, true),
            ("source/helper.luc", helper_src, false),
            ("constraint/alchitry.acf", acf_src, false),
        ],
    );
    let top_id = ids[0].1;
    let helper_id = ids[1].1;
    let acf_id = ids[2].1;

    let sv_panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let sv_panel = shell
                .update(cx, |shell, cx| shell.open_sv_preview(window, cx))
                .unwrap();
            window.render_frame(cx);
            sv_panel
        })
        .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
            && sv_panel.read(cx).source_file == Some(top_id)
    });
    assert!(sv_panel_text(&sv_panel, cx).contains("module alchitry_top"));
    assert!(cx.update(|cx| sv_panel.read(cx).follow_active));

    // Focusing a non-Lucid (.acf) file should keep the preview on the last Lucid file.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(acf_id, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(cx.update(|cx| sv_panel.read(cx).source_file), Some(top_id));

    // Focusing another Lucid file should auto-switch the SV preview.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(helper_id, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
            && sv_panel.read(cx).source_file == Some(helper_id)
    });
    assert!(
        sv_panel_text(&sv_panel, cx).contains("module helper"),
        "expected SV preview to follow helper.luc"
    );

    // Disable Follow Active Lucid File, then switch back to alchitry_top.luc.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("sv-preview-follow-toggle", cx);
        window.render_frame(cx);
        assert!(!sv_panel.read(cx).follow_active);
        shell.update(cx, |shell, cx| {
            shell.open_file(top_id, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(
        cx.update(|cx| sv_panel.read(cx).source_file),
        Some(helper_id),
        "pinned SV preview must not switch when Follow Active is off"
    );

    // Re-enabling Follow Active Lucid File should immediately switch to the active Lucid file.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("sv-preview-follow-toggle", cx);
        window.render_frame(cx);
        assert!(sv_panel.read(cx).follow_active);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
            && sv_panel.read(cx).source_file == Some(top_id)
    });
    assert!(sv_panel_text(&sv_panel, cx).contains("module alchitry_top"));
}

#[gpui_kit::test]
fn sv_preview_shows_non_destructive_error_banner_and_recovers(cx: &mut TestAppContext) {
    let valid_src = "\
module alchitry_top (input clk, output led[8]) {
    always {
        led = 8h24
    }
}
";
    let (_dir, window_handle, shell, _) =
        open_custom_lucid_project(cx, &[("source/alchitry_top.luc", valid_src, true)]);

    let (editor_state, sv_panel) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let editor_state = shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone();
            let sv_panel = shell
                .update(cx, |shell, cx| shell.open_sv_preview(window, cx))
                .unwrap();
            window.render_frame(cx);
            (editor_state, sv_panel)
        })
        .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
    });
    let last_good_sv = sv_panel_text(&sv_panel, cx);
    assert!(
        last_good_sv.contains("8'h24") || last_good_sv.contains("8'b00100100"),
        "expected initial SV to contain 8h24/8'b00100100, got:\n{last_good_sv}"
    );

    // Introduce an elaboration error into the Lucid file.
    let broken_src = "\
module alchitry_top (input clk, output led[8]) {
    always {
        led = does_not_exist
    }
}
";
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor_state.update(cx, |state, cx| {
            state.replace_all(broken_src.to_owned(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::Error
    });

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sv-preview-error-banner").is_some(),
            "error banner should be shown when Lucid file has errors"
        );
        assert!(!sv_panel.read(cx).diagnostics.is_empty());
    })
    .unwrap();

    // Last good SystemVerilog should remain preserved underneath the error banner.
    assert_eq!(sv_panel_text(&sv_panel, cx), last_good_sv);

    // Fix the error and confirm the banner clears and SV updates.
    let fixed_src = "\
module alchitry_top (input clk, output led[8]) {
    always {
        led = 8h3C
    }
}
";
    cx.update_window(window_handle.into(), |_, window, cx| {
        editor_state.update(cx, |state, cx| {
            state.replace_all(fixed_src.to_owned(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
    });

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sv-preview-error-banner").is_none(),
            "error banner should disappear once Lucid file is valid again"
        );
    })
    .unwrap();
    let recovered_sv = sv_panel_text(&sv_panel, cx);
    assert!(
        recovered_sv.contains("8'h3C") || recovered_sv.contains("8'b00111100"),
        "expected recovered SV to contain 8h3C/8'b00111100, got:\n{recovered_sv}"
    );
}

#[gpui_kit::test]
fn sv_preview_switches_between_multiple_modules_in_same_lucid_file(cx: &mut TestAppContext) {
    let multi_src = "\
module alpha (input a, output b) {
    always { b = a }
}

module beta (input x, output y) {
    always { y = ~x }
}
";
    let (_dir, window_handle, shell, _) =
        open_custom_lucid_project(cx, &[("source/multi.luc", multi_src, true)]);

    let sv_panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let sv_panel = shell
                .update(cx, |shell, cx| shell.open_sv_preview(window, cx))
                .unwrap();
            window.render_frame(cx);
            sv_panel
        })
        .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
    });

    assert_eq!(cx.update(|cx| sv_panel.read(cx).modules.len()), 2);
    assert!(sv_panel_text(&sv_panel, cx).contains("module alpha"));

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(window.try_find("sv-preview-module-selector").is_some());
        window.click(("sv-preview-module", 1usize), cx);
        window.render_frame(cx);
    })
    .unwrap();

    assert!(
        sv_panel_text(&sv_panel, cx).contains("module beta"),
        "clicking second module selector button should display beta"
    );

    // Closing the SV preview removes it from WorkspaceShell cleanly.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let panel_id = sv_panel.entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_sv_preview_panel(panel_id, window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).sv_preview_panels.is_empty());
    })
    .unwrap();
}

#[gpui_kit::test]
fn sv_preview_param_toolbar_for_monomorphized_modules_only_and_live_updates(
    cx: &mut TestAppContext,
) {
    let top_src = "\
module alchitry_top (input clk, output led) {
    always { led = clk }
}
";
    let generic_src = "\
module generic_reg #(
    WIDTH = 8
) (
    input d[WIDTH],
    output q[WIDTH]
) {
    always { q = d }
}
";
    let mono_src = "\
module mono_pad #(
    WIDTH ~ 4 : WIDTH > 0,
    EXTRA = 2
) (
    input a[WIDTH],
    output y[WIDTH + EXTRA]
) {
    always { y = c{EXTRAx{1b0}, a} }
}
";

    let (_dir, window_handle, shell, ids) = open_custom_lucid_project(
        cx,
        &[
            ("source/alchitry_top.luc", top_src, true),
            ("source/generic_reg.luc", generic_src, false),
            ("source/mono_pad.luc", mono_src, false),
        ],
    );
    let generic_id = ids[1].1;
    let mono_id = ids[2].1;

    let sv_panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.open_file(generic_id, window, cx);
            });
            let sv_panel = shell
                .update(cx, |shell, cx| shell.open_sv_preview(window, cx))
                .unwrap();
            window.render_frame(cx);
            sv_panel
        })
        .unwrap();

    // Generic module: detached preview works, stays generic, and omits the parameter toolbar.
    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
            && sv_panel.read(cx).source_file == Some(generic_id)
    });
    let generic_sv = sv_panel_text(&sv_panel, cx);
    assert!(
        generic_sv.contains("parameter WIDTH ="),
        "expected generic parameter in SV:\n{generic_sv}"
    );
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("sv-preview-param-bar").is_none(),
            "generic modules should not show the inlined parameter toolbar"
        );
    })
    .unwrap();

    // Monomorphized module: toolbar appears auto-populated with test (~) and default (=) values.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(mono_id, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::UpToDate
            && sv_panel.read(cx).source_file == Some(mono_id)
    });

    let initial_mono_sv = sv_panel_text(&sv_panel, cx);
    assert!(
        initial_mono_sv.contains("module mono_pad")
            && initial_mono_sv.contains("[(4)-1:0] a")
            && initial_mono_sv.contains("[(6)-1:0] y"),
        "expected default/test-specialized SV for mono_pad, got:\n{initial_mono_sv}"
    );

    let width_input = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("sv-preview-param-bar").is_some(),
                "monomorphized module should render the parameter toolbar"
            );
            assert!(
                window.try_find("sv-preview-params-reset").is_none(),
                "reset button should stay hidden until a parameter is edited"
            );
            let entries = sv_panel.read(cx).active_param_entries().unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].meta.name, "WIDTH");
            assert!(entries[0].meta.test_only);
            assert_eq!(entries[0].input.read(cx).value().as_str(), "4");
            assert_eq!(entries[1].meta.name, "EXTRA");
            assert!(!entries[1].meta.test_only);
            assert_eq!(entries[1].input.read(cx).value().as_str(), "2");
            entries[0].input.clone()
        })
        .unwrap();

    // Edit WIDTH to 8 in the toolbar and verify live SV update + Reset button visibility.
    cx.update_window(window_handle.into(), |_, window, cx| {
        width_input.update(cx, |state, cx| {
            state.set_value("8".to_owned(), window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        let panel = sv_panel.read(cx);
        let text = panel.editor.read(cx).value();
        panel.status == SvPreviewStatus::UpToDate
            && text.contains("[(8)-1:0] a")
            && text.contains("[(10)-1:0] y")
    });
    let sv_width_8 = sv_panel_text(&sv_panel, cx);
    assert!(
        sv_width_8.contains("[(8)-1:0] a") && sv_width_8.contains("[(10)-1:0] y"),
        "expected SV to update for WIDTH = 8, got:\n{sv_width_8}"
    );
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sv-preview-params-reset").is_some());
    })
    .unwrap();

    // Violate constraint (WIDTH = 0) and confirm non-destructive error banner preserves last good SV.
    cx.update_window(window_handle.into(), |_, window, cx| {
        width_input.update(cx, |state, cx| {
            state.set_value("0".to_owned(), window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        sv_panel.read(cx).status == SvPreviewStatus::Error
    });
    assert_eq!(sv_panel_text(&sv_panel, cx), sv_width_8);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sv-preview-error-banner").is_some());
        assert!(
            sv_panel
                .read(cx)
                .error_message
                .as_deref()
                .is_some_and(|msg| msg.contains("WIDTH > 0"))
        );

        // Clicking Reset restores default/test values and clears the error banner.
        window.click("sv-preview-params-reset", cx);
        window.render_frame(cx);
    })
    .unwrap();

    wait_until(cx, window_handle, Duration::from_secs(5), |cx| {
        let panel = sv_panel.read(cx);
        let text = panel.editor.read(cx).value();
        panel.status == SvPreviewStatus::UpToDate
            && text.contains("[(4)-1:0] a")
            && text.contains("[(6)-1:0] y")
    });
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sv-preview-error-banner").is_none());
        assert!(window.try_find("sv-preview-params-reset").is_none());
        assert_eq!(width_input.read(cx).value().as_str(), "4");
    })
    .unwrap();
}
