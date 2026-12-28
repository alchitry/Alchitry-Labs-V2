use std::path::PathBuf;

use alchitry_diagnostics::FileId;
use alchitry_project::{NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, Entity, TestAppContext, WindowHandle, base::Root, px, test::TestWindowExt,
};

use crate::workspace::WorkspaceShell;

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn open_project_with_helper_file(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    PathBuf,
    PathBuf,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    FileId,
    FileId,
) {
    let (directory, project_path) = project();
    let helper_path = create_project_file(
        &project_path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (top_id, helper_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);
            let (top_id, helper_id) = shell.read(cx).shared.documents.borrow().iter().fold(
                (None, None),
                |(top, helper), doc| {
                    if doc.path.ends_with("alchitry_top.luc") {
                        (Some(doc.id), helper)
                    } else if doc.path == helper_path {
                        (top, Some(doc.id))
                    } else {
                        (top, helper)
                    }
                },
            );
            (top_id.unwrap(), helper_id.unwrap())
        })
        .unwrap();
    (
        directory,
        project_path,
        helper_path,
        window_handle,
        shell,
        top_id,
        helper_id,
    )
}

#[gpui_kit::test]
fn project_panel_smooth_scrolls_on_wheel_input(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let mut last_file_path = None;
    for index in 0..30 {
        let relative = PathBuf::from(format!("source/extra_module_{index:02}.luc"));
        let name = format!("extra_module_{index:02}");
        let path = create_project_file(
            &project_path,
            relative,
            NewFileKind::Lucid,
            &format!("module {name} () {{\n}}\n"),
        )
        .unwrap();
        last_file_path = Some(path);
    }
    let last_file_path = last_file_path.unwrap();

    let (window_handle, shell) = workspace(cx);
    let scroll_handle = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            shell
                .read(cx)
                .project_panel
                .read(cx)
                .scroll
                .scroll_handle()
                .clone()
        })
        .unwrap();

    let (panel_center, target_y, max_y) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let max_y = f64::from(f32::from(scroll_handle.max_offset().y));
            assert!(
                max_y > 100.0,
                "expected project panel to overflow vertically, got max_offset.y={max_y}"
            );
            assert_eq!(scroll_handle.offset().y, px(0.));

            let bounds = window.find("project-region").bounds();
            let pos = bounds.center();
            let line_height = f64::from(f32::from(window.line_height()));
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

            let first_y = f64::from(f32::from(scroll_handle.offset().y));
            let target_y = (-3.0 * line_height).clamp(-max_y, 0.0);
            assert!(
                first_y < 0.0 && first_y > target_y + 1.0,
                "project panel: expected smooth partial first step between 0 and {target_y}, got {first_y}"
            );
            (pos, target_y, max_y)
        })
        .unwrap();

    let mut prev_y = f64::from(f32::from(scroll_handle.offset().y));
    let mut saw_intermediate = false;
    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        let current_y = cx
            .update_window(window_handle.into(), |_, window, cx| {
                window.simulate_next_frame(cx);
                window.render_frame(cx);
                f64::from(f32::from(scroll_handle.offset().y))
            })
            .unwrap();
        assert!(
            current_y <= prev_y + 0.01,
            "project panel: scroll moved backwards ({current_y} > {prev_y})"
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
        "project panel: expected multiple smooth animation steps"
    );
    assert!(
        (prev_y - target_y).abs() < 0.5,
        "project panel: expected smooth scroll to settle near {target_y}, got {prev_y}"
    );

    // Scroll to the bottom, click the last file button, and verify it opens.
    let last_file_id = cx
        .update_window(window_handle.into(), |_, window, cx| {
            scroll_handle.set_offset(gpui_kit::point(px(0.), px(-(max_y as f32))));
            shell.update(cx, |shell, cx| {
                shell.project_panel.update(cx, |_, cx| cx.notify());
            });
            window.render_frame(cx);
            let last_file_id = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == last_file_path)
                .unwrap()
                .id;
            let button_id = format!("project-file-{}", last_file_id.0);
            let button_bounds = window.find(button_id.clone()).bounds();
            let panel_bounds = window.find("project-region").bounds();
            assert!(
                button_bounds.bottom() <= panel_bounds.bottom() + px(1.),
                "expected bottom project file to scroll into view: button={button_bounds:?}, panel={panel_bounds:?}"
            );
            window.click(button_id, cx);
            window.render_frame(cx);
            last_file_id
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(last_file_id)
        );

        // External scroll (e.g., scrollbar drag or jump) cancels active wheel animation cleanly.
        scroll_handle.set_offset(gpui_kit::point(px(0.), px(0.)));
        shell.update(cx, |shell, cx| {
            shell.project_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);

        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                position: panel_center,
                delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
                modifiers: window.modifiers(),
                ..Default::default()
            }),
            cx,
        );
        window.render_frame(cx);

        let external_y = -(max_y as f32 * 0.75);
        scroll_handle.set_offset(gpui_kit::point(px(0.), px(external_y)));
        shell.update(cx, |shell, cx| {
            shell.project_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        let after_jump = f32::from(scroll_handle.offset().y);
        assert!(
            (after_jump - external_y).abs() < 1.0,
            "project panel: expected immediate jump to {external_y}, got {after_jump}"
        );
    })
    .unwrap();

    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let external_y = -(max_y as f32 * 0.75);
        let after_tick = f32::from(scroll_handle.offset().y);
        assert!(
            (after_tick - external_y).abs() < 1.0,
            "project panel: expected external scroll to stay at {external_y}, got {after_tick}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_tree_components_start_collapsed_and_folder_animates_collapse_expand(
    cx: &mut TestAppContext,
) {
    let (_directory, _project_path, _helper_path, window_handle, shell, _top_id, helper_id) =
        open_project_with_helper_file(cx);

    let expanded_height = cx
        .update_window(window_handle.into(), |_, window, cx| {
            assert!(window.try_find("project-folder-root").is_some());
            assert!(window.try_find("project-folder-group:Sources").is_some());
            assert!(
                window
                    .try_find("project-folder-group:Constraints")
                    .is_some()
            );
            assert!(
                window
                    .try_find("project-folder-group:Testbenches")
                    .is_some()
            );
            assert!(
                window
                    .try_find("project-folder-group:Sources/Components")
                    .is_some()
            );
            assert!(
                window
                    .try_find("project-folder-group:Constraints/Components")
                    .is_some()
            );
            // The Components section starts collapsed, hiding its component files.
            assert!(
                shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:Sources/Components")
            );
            assert!(
                shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:Constraints/Components")
            );
            let component_ids: Vec<u32> = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|doc| {
                    doc.path
                        .to_string_lossy()
                        .starts_with("alchitry-component:")
                })
                .map(|doc| doc.id.0)
                .collect();
            assert!(
                !component_ids.is_empty(),
                "expected the template project to include component files"
            );
            for id in component_ids {
                assert!(
                    window.try_find(format!("project-file-{id}")).is_none(),
                    "component file {id} should be hidden while Components is collapsed"
                );
            }

            assert!(
                window
                    .try_find(format!("project-file-{}", helper_id.0))
                    .is_some()
            );
            let expanded_height = window
                .find("tree-reveal-group:Sources")
                .bounds()
                .size
                .height;
            window.click("project-folder-group:Sources", cx);
            window.render_frame(cx);
            assert!(
                shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:Sources")
            );
            assert!(
                window
                    .try_find(format!("project-file-{}", helper_id.0))
                    .is_some(),
                "children should remain mounted during collapse"
            );
            expanded_height
        })
        .unwrap();

    cx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let reveal = window.find("tree-reveal-group:Sources").bounds();
        let natural_content = window.find("tree-content-group:Sources").bounds();
        assert!(
            reveal.size.height > px(1.) && reveal.size.height < expanded_height - px(1.),
            "expected an intermediate collapsed height, full={expanded_height:?}, current={:?}",
            reveal.size.height
        );
        assert!(
            (natural_content.bottom() - reveal.bottom()).abs() <= px(0.5),
            "collapsing content should remain bottom-aligned: content={natural_content:?}, reveal={reveal:?}"
        );
        assert!(
            window
                .try_find(format!("project-file-{}", helper_id.0))
                .is_some(),
            "children should remain mounted until the collapse settles"
        );
    })
    .unwrap();

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("project-file-{}", helper_id.0))
                .is_none(),
            "children should unmount after the collapse settles"
        );
        window.click("project-folder-group:Sources", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("project-file-{}", helper_id.0))
                .is_some(),
            "children should mount as soon as expansion starts"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_tree_reduced_motion_collapses_folders_immediately(cx: &mut TestAppContext) {
    let (_directory, _project_path, _helper_path, window_handle, _shell, _top_id, helper_id) =
        open_project_with_helper_file(cx);

    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(
            window
                .try_find(format!("project-file-{}", helper_id.0))
                .is_some()
        );
        window.click("project-folder-group:Sources", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(format!("project-file-{}", helper_id.0))
                .is_none(),
            "reduced motion should collapse children immediately"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn rename_project_file_validates_extension_and_preserves_dirty_buffers(cx: &mut TestAppContext) {
    let (directory, _project_path, helper_path, window_handle, shell, top_id, helper_id) =
        open_project_with_helper_file(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(helper_id, window, cx);
            shell
                .shared
                .documents
                .borrow_mut()
                .update_text(top_id, "// keep dirty top\n".to_owned());
            shell
                .shared
                .documents
                .borrow_mut()
                .update_text(helper_id, "module helper_renamed () {\n}\n".to_owned());
            shell.start_rename_file(helper_id, window, cx);
        });
        window.render_frame(cx);

        // Incompatible extension is rejected without losing form state.
        shell.update(cx, |shell, cx| {
            shell.rename_input.update(cx, |input, cx| {
                input.set_value("bad_name.sv", window, cx);
            });
            shell.submit_rename_file(window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).rename_error.is_some());
        assert!(helper_path.exists());

        // Valid rename succeeds, moves disk file, and preserves dirty buffers in both files.
        shell.update(cx, |shell, cx| {
            shell.rename_input.update(cx, |input, cx| {
                input.set_value("helper_renamed", window, cx);
            });
            shell.submit_rename_file(window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).rename_target_file.is_none());
        let renamed_path = directory.0.join("project/source/helper_renamed.luc");
        assert!(renamed_path.is_file() && !helper_path.exists());

        let docs = shell.read(cx).shared.documents.borrow();
        let top_doc = docs
            .iter()
            .find(|d| d.path.ends_with("alchitry_top.luc"))
            .unwrap();
        let renamed_doc = docs.iter().find(|d| d.path == renamed_path).unwrap();
        assert!(top_doc.dirty);
        assert_eq!(top_doc.text, "// keep dirty top\n");
        assert!(renamed_doc.dirty);
        assert_eq!(renamed_doc.text, "module helper_renamed () {\n}\n");
    })
    .unwrap();
}

#[gpui_kit::test]
fn delete_project_file_removes_file_and_preserves_other_dirty_buffers(cx: &mut TestAppContext) {
    let (_directory, project_path, helper_path, window_handle, shell, top_id, _helper_id) =
        open_project_with_helper_file(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell
                .shared
                .documents
                .borrow_mut()
                .update_text(top_id, "// keep dirty top\n".to_owned());
            shell.delete_project_file_path(project_path, helper_path.clone(), window, cx);
        });
        window.render_frame(cx);
        assert!(!helper_path.exists());
        let docs = shell.read(cx).shared.documents.borrow();
        assert!(docs.iter().all(|d| d.path != helper_path));
        let top_doc = docs
            .iter()
            .find(|d| d.path.ends_with("alchitry_top.luc"))
            .unwrap();
        assert!(top_doc.dirty);
        assert_eq!(top_doc.text, "// keep dirty top\n");
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_tree_nested_expansion_keeps_parent_stationary_and_uses_full_width(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sources_y, sources_width) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);
            let sources_y = window
                .find("project-folder-group:Sources")
                .bounds()
                .origin
                .y;
            let sources_width = window.find("tree-reveal-group:Sources").bounds().size.width;
            window.click("project-folder-group:Sources/Components", cx);
            window.render_frame(cx);
            (sources_y, sources_width)
        })
        .unwrap();

    cx.executor()
        .advance_clock(std::time::Duration::from_millis(100));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let sources = window
            .find("project-folder-group:Sources")
            .bounds();
        let nested_reveal = window
            .find("tree-reveal-group:Sources/Components")
            .bounds();
        assert_eq!(
            sources.origin.y, sources_y,
            "the Sources row should remain stationary while a nested folder expands"
        );
        assert!(
            (nested_reveal.size.width - sources_width).abs() <= px(0.5),
            "nested reveal should use the full Sources width: sources={sources_width:?}, nested={:?}",
            nested_reveal.size.width
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn delete_project_file_uses_alchitry_confirmation_dialog(cx: &mut TestAppContext) {
    let (_directory, _project_path, helper_path, window_handle, shell, _top_id, helper_id) =
        open_project_with_helper_file(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.request_delete_file(helper_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    // Cancelling leaves the file intact on disk and in the project.
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("delete file confirmation dialog should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(helper_path.exists());
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);

    // Confirming deletes the file from disk and removes it from the project.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.request_delete_file(helper_id, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("delete file confirmation dialog should re-open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!helper_path.exists());
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .all(|doc| doc.path != helper_path)
        );
    });
}

#[gpui_kit::test]
fn project_tree_constraint_components_omit_redundant_constraints_folder(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);

        let alchitry_acf_id = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .iter()
            .find(|doc| {
                doc.path
                    .to_string_lossy()
                    .ends_with("Constraints/alchitry.acf")
            })
            .expect("expected template project to include Constraints/alchitry.acf")
            .id;

        assert!(
            window
                .try_find(format!("project-file-{}", alchitry_acf_id.0))
                .is_none(),
            "component constraint should be hidden while Constraints/Components is collapsed"
        );

        window.click("project-folder-group:Constraints/Components", cx);
        window.render_frame(cx);

        assert!(
            window
                .try_find("project-folder-group:Constraints/Components/Constraints")
                .is_none(),
            "redundant Constraints subfolder should not exist under Constraints/Components"
        );
        assert!(
            window
                .try_find(format!("project-file-{}", alchitry_acf_id.0))
                .is_some(),
            "alchitry.acf should appear directly under Constraints/Components"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_panel_switches_files_and_hierarchy_and_opens_module_definitions(
    cx: &mut TestAppContext,
) {
    use crate::panels::project::SidebarMode;

    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    std::fs::write(
        &top_path,
        r#"module alchitry_top (
    input clk,
    input rst_n,
    output led[8],
    input usb_rx,
    output usb_tx
) {
    sig rst
    .clk(clk) {
        reset_conditioner reset_cond
        .rst(rst) {
            counter ctr[2]
            sv_helper u_sv
            missing_ip u_missing
        }
    }
    always {
        reset_cond.in = ~rst_n
        rst = reset_cond.out
        led = 8h00
        usb_tx = usb_rx
    }
}
"#,
    )
    .unwrap();
    let counter_path = create_project_file(
        &project_path,
        "source/counter.luc",
        NewFileKind::Lucid,
        "module counter (\n    input clk,\n    input rst\n) {\n    always {}\n}\n",
    )
    .unwrap();
    let sv_path = create_project_file(
        &project_path,
        "source/sv_helper.sv",
        NewFileKind::SystemVerilog,
        "module sv_helper (\n    input logic clk,\n    input logic rst\n);\nendmodule\n",
    )
    .unwrap();
    let _orphan_path = create_project_file(
        &project_path,
        "source/orphan.luc",
        NewFileKind::Lucid,
        "module orphan () {\n    always {}\n}\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (counter_id, sv_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);

            assert_eq!(
                shell.read(cx).project_panel.read(cx).mode(),
                SidebarMode::Files
            );
            assert!(window.try_find("project-folder-root").is_some());
            assert!(window.try_find("project-hierarchy-view").is_none());

            let docs = shell.read(cx).shared.documents.borrow();
            let counter_id = docs.iter().find(|d| d.path == counter_path).unwrap().id;
            let sv_id = docs.iter().find(|d| d.path == sv_path).unwrap().id;
            drop(docs);

            // Switch to Hierarchy mode
            window.click("project-mode-hierarchy", cx);
            window.render_frame(cx);
            assert_eq!(
                shell.read(cx).project_panel.read(cx).mode(),
                SidebarMode::Hierarchy
            );
            assert!(window.try_find("project-hierarchy-view").is_some());
            assert!(window.try_find("hierarchy-node-alchitry_top").is_some());
            assert!(
                window
                    .try_find("hierarchy-node-alchitry_top/reset_cond")
                    .is_some()
            );
            assert!(window.try_find("hierarchy-node-alchitry_top/ctr").is_some());
            assert!(
                window
                    .try_find("hierarchy-node-alchitry_top/u_sv")
                    .is_some()
            );
            assert!(
                window
                    .try_find("hierarchy-node-alchitry_top/u_missing")
                    .is_some()
            );

            // Unreferenced group starts collapsed, expands on click
            assert!(window.try_find("hierarchy-group-unreferenced").is_some());
            assert!(
                window
                    .try_find("hierarchy-node-unreferenced/orphan")
                    .is_none()
            );
            window.click("hierarchy-group-unreferenced", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find("hierarchy-node-unreferenced/orphan")
                    .is_some()
            );

            // Clicking a Lucid hierarchy instance opens its module definition file
            window.click("hierarchy-node-alchitry_top/ctr", cx);
            window.render_frame(cx);
            (counter_id, sv_id)
        })
        .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(counter_id)
        );
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .any(|entry| entry.panel.read(cx).file == counter_id)
        );

        // Clicking a SystemVerilog hierarchy instance opens its .sv module definition file
        window.click("hierarchy-node-alchitry_top/u_sv", cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(sv_id));
        assert!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .any(|entry| entry.panel.read(cx).file == sv_id)
        );

        // Switch back to Files mode
        window.click("project-mode-files", cx);
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).project_panel.read(cx).mode(),
            SidebarMode::Files
        );
        assert!(window.try_find("project-folder-root").is_some());
        assert!(window.try_find("project-hierarchy-view").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_panel_outline_displays_symbols_and_jumps_cursor_on_click(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let demo_source = r#"module fsm_demo (
    input clk
) {
    enum States { IDLE, RUN }
    const LIMIT = 4
    sig ready
    .clk(clk) {
        dff state[$width(States)]
    }
    always {
        ready = 1
        state.d = States.RUN
    }
}
"#;
    let demo_path = create_project_file(
        &project_path,
        "source/fsm_demo.luc",
        NewFileKind::Lucid,
        demo_source,
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    let (demo_id, run_offset, always_offset) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            let demo_id = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == demo_path)
                .unwrap()
                .id;
            shell.update(cx, |shell, cx| {
                shell.open_file(demo_id, window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);

            assert!(!shell.read(cx).project_panel.read(cx).is_outline_collapsed());
            assert!(window.try_find("project-outline-section").is_some());
            assert!(window.try_find("outline-item-fsm_demo").is_some());
            assert!(window.try_find("outline-item-fsm_demo/clk").is_some());
            assert!(window.try_find("outline-item-fsm_demo/States").is_some());
            assert!(
                window
                    .try_find("outline-item-fsm_demo/States/IDLE")
                    .is_some()
            );
            assert!(
                window
                    .try_find("outline-item-fsm_demo/States/RUN")
                    .is_some()
            );
            assert!(window.try_find("outline-item-fsm_demo/LIMIT").is_some());
            assert!(window.try_find("outline-item-fsm_demo/ready").is_some());
            assert!(window.try_find("outline-item-fsm_demo/state").is_some());
            assert!(window.try_find("outline-item-fsm_demo/always").is_some());

            // Start cursor at 0 and click the RUN enum state in Outline
            let editor = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == demo_id)
                .unwrap()
                .panel
                .read(cx)
                .editor
                .clone();
            editor.update(cx, |state, cx| {
                state.set_selected_range(0..0, cx);
            });

            let run_offset = demo_source.find("RUN }").unwrap();
            let always_offset = demo_source.find("always {").unwrap();
            window.click("outline-item-fsm_demo/States/RUN", cx);
            window.render_frame(cx);
            (demo_id, run_offset, always_offset)
        })
        .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let cursor = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == demo_id)
            .unwrap()
            .panel
            .read(cx)
            .editor
            .read(cx)
            .selected_range();
        assert_eq!(cursor, run_offset..run_offset);

        // Scroll outline to the bottom and click the `always` block
        let outline_scroll = shell
            .read(cx)
            .project_panel
            .read(cx)
            .outline_scroll
            .scroll_handle()
            .clone();
        let max_y = outline_scroll.max_offset().y;
        outline_scroll.set_offset(gpui_kit::point(px(0.), -max_y));
        shell.update(cx, |shell, cx| {
            shell.project_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        window.click("outline-item-fsm_demo/always", cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let cursor = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == demo_id)
            .unwrap()
            .panel
            .read(cx)
            .editor
            .read(cx)
            .selected_range();
        assert_eq!(cursor, always_offset..always_offset);

        // Collapse and re-expand the Outline section
        window.click("project-outline-toggle", cx);
        window.render_frame(cx);
        assert!(shell.read(cx).project_panel.read(cx).is_outline_collapsed());
        assert!(window.try_find("outline-item-fsm_demo").is_none());

        window.click("project-outline-toggle", cx);
        window.render_frame(cx);
        assert!(!shell.read(cx).project_panel.read(cx).is_outline_collapsed());
        assert!(window.try_find("outline-item-fsm_demo").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn hierarchy_tree_aligns_sibling_leaf_and_parent_badges_and_labels(cx: &mut TestAppContext) {
    use gpui_kit::ElementId;

    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    std::fs::write(
        &top_path,
        r#"module alchitry_top (
    input clk,
    input rst_n,
    output led[8],
    input usb_rx,
    output usb_tx
) {
    leaf_mod leaf_child
    parent_mod parent_child
    always {
        led = 8h00
        usb_tx = usb_rx
    }
}
"#,
    )
    .unwrap();
    create_project_file(
        &project_path,
        "source/leaf_mod.luc",
        NewFileKind::Lucid,
        "module leaf_mod () {\n    always {}\n}\n",
    )
    .unwrap();
    create_project_file(
        &project_path,
        "source/parent_mod.luc",
        NewFileKind::Lucid,
        "module parent_mod () {\n    grandchild_mod grandchild\n    always {}\n}\n",
    )
    .unwrap();
    create_project_file(
        &project_path,
        "source/grandchild_mod.luc",
        NewFileKind::Lucid,
        "module grandchild_mod () {\n    always {}\n}\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);

        window.click("project-mode-hierarchy", cx);
        window.render_frame(cx);

        let assert_aligned = |window: &gpui_kit::Window, context: &str| {
            let tree_id = ElementId::from("hierarchy-tree");
            let leaf_badge = window
                .find((
                    tree_id.clone(),
                    "tree-leading-badge-hierarchy:alchitry_top/leaf_child".to_owned(),
                ))
                .bounds();
            let parent_badge = window
                .find((
                    tree_id.clone(),
                    "tree-leading-badge-hierarchy:alchitry_top/parent_child".to_owned(),
                ))
                .bounds();
            let grandchild_badge = window
                .find((
                    tree_id.clone(),
                    "tree-leading-badge-hierarchy:alchitry_top/parent_child/grandchild".to_owned(),
                ))
                .bounds();
            let leaf_label = window
                .find((
                    tree_id.clone(),
                    "tree-label-hierarchy:alchitry_top/leaf_child".to_owned(),
                ))
                .bounds();
            let parent_label = window
                .find((
                    tree_id,
                    "tree-label-hierarchy:alchitry_top/parent_child".to_owned(),
                ))
                .bounds();

            assert!(
                (leaf_badge.origin.x - parent_badge.origin.x).abs() <= px(0.5),
                "{context}: sibling leaf and parent badges should align: leaf={leaf_badge:?}, parent={parent_badge:?}"
            );
            assert!(
                (leaf_label.origin.x - parent_label.origin.x).abs() <= px(0.5),
                "{context}: sibling leaf and parent labels should align: leaf={leaf_label:?}, parent={parent_label:?}"
            );
            assert!(
                ((grandchild_badge.origin.x - parent_badge.origin.x) - px(14.0)).abs() <= px(0.5),
                "{context}: child badge should be indented by one indent_step (14px): parent={parent_badge:?}, grandchild={grandchild_badge:?}"
            );
        };

        assert_aligned(window, "default scale");

        // Re-check at a scaled rem size (1.25x UI scale) to ensure the spacer
        // tracks the chevron's rem-based width and flex gap.
        window.set_rem_size(px(22.5));
        window.render_frame(cx);
        assert_aligned(window, "scaled rem size (22.5px)");
    })
    .unwrap();
}
