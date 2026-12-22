use std::path::PathBuf;

use alchitry_project::{Language, NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, Axis, Focusable, Keystroke, MouseButton, TestAppContext, VisualTestContext,
    base::Placement,
    component::{
        ActiveTheme,
        dock::{BasePanel, DockPlacement, InsertTarget, Panel, PanelId},
    },
    px,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};

use crate::{
    services::settings::{EditorLayout, SavedPane, SavedTab},
    workspace::SplitEditorRight,
};

use super::support::{
    has_split_axis, open_project_for_ui_test, project, tab_group_panels, workspace,
};

fn saved_tab_groups(pane: &SavedPane) -> Vec<Vec<PathBuf>> {
    match pane {
        SavedPane::Split { children, .. } => children
            .iter()
            .flat_map(|child| saved_tab_groups(&child.pane))
            .collect(),
        SavedPane::Tabs { tabs, .. } => vec![
            tabs.iter()
                .filter_map(|tab| match tab {
                    SavedTab::File { path } => Some(path.clone()),
                    SavedTab::SerialTerminal
                    | SavedTab::RegisterInterface
                    | SavedTab::Simulation => None,
                })
                .collect(),
        ],
    }
}

#[gpui_kit::test]
fn editor_layout_capture_and_restore_preserves_split_tabs_and_active_file(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let file = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| document.language == Language::Lucid && !document.read_only)
                .map(|document| (document.id, document.path.clone()))
                .next()
        })
        .unwrap();
    let file = file.expect("project should contain an editable Lucid file");

    let saved = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.open_file(file.0, window, cx);
                shell.on_split_editor_right(&SplitEditorRight, window, cx);
            });
            window.render_frame(cx);
            shell
                .read(cx)
                .capture_editor_layout(cx)
                .expect("editor layout should contain the open files")
        })
        .unwrap();
    let saved_groups = saved_tab_groups(&saved.center);
    assert_eq!(saved_groups.len(), 2, "saved layout: {:?}", saved.center);
    assert_eq!(saved.active_file.as_deref(), Some(file.1.as_path()));

    let restored = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.reset_editor_tabs(window, cx);
                assert!(shell.restore_editor_layout(&saved, window, cx));
            });
            window.render_frame(cx);
            shell
                .read(cx)
                .capture_editor_layout(cx)
                .expect("restored editor layout should contain the open files")
        })
        .unwrap();
    let restored_groups = saved_tab_groups(&restored.center);
    assert_eq!(restored_groups.len(), 2);
    assert_eq!(restored_groups, saved_groups);
    assert_eq!(restored.active_file, saved.active_file);
}

#[gpui_kit::test]
fn editor_layout_restore_skips_missing_files(cx: &mut TestAppContext) {
    let (directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let existing = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .map(|document| document.path.clone())
                .unwrap()
        })
        .unwrap();
    let missing = directory.0.join("removed.luc");
    let layout = EditorLayout {
        center: SavedPane::Tabs {
            tabs: vec![
                SavedTab::File {
                    path: missing.clone(),
                },
                SavedTab::File {
                    path: existing.clone(),
                },
            ],
            active: 0,
        },
        active_file: Some(missing),
    };

    let restored = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.reset_editor_tabs(window, cx);
                assert!(shell.restore_editor_layout(&layout, window, cx));
            });
            window.render_frame(cx);
            shell
                .read(cx)
                .capture_editor_layout(cx)
                .expect("remaining file should be restored")
        })
        .unwrap();
    assert_eq!(
        saved_tab_groups(&restored.center),
        vec![vec![existing.clone()]]
    );
    assert_eq!(restored.active_file, Some(existing));
}

#[gpui_kit::test]
fn split_editors_share_edits_and_close_duplicates(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let (file, initial) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let shell_state = shell.read(cx);
            let documents = shell_state.shared.documents.borrow();
            let document = documents
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .unwrap();
            (document.id, document.text.clone())
        })
        .unwrap();

    let editors = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click(format!("project-file-{}", file.0), cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file));

            shell.update(cx, |shell, cx| {
                shell.on_split_editor_right(&SplitEditorRight, window, cx);
            });
            window.render_frame(cx);

            let matching_panels = shell
                .read(cx)
                .editor_panels
                .iter()
                .filter(|entry| entry.panel.read(cx).file == file)
                .map(|entry| entry.panel.clone())
                .collect::<Vec<_>>();
            assert_eq!(matching_panels.len(), 2);
            let panel_ids = matching_panels
                .iter()
                .map(|panel| PanelId::from(panel.entity_id()))
                .collect::<Vec<_>>();
            assert!(has_split_axis(
                shell
                    .read(cx)
                    .dock_area
                    .read(cx)
                    .layout(DockPlacement::Center)
                    .unwrap()
                    .root(),
                Axis::Horizontal,
                &panel_ids
            ));

            let editors = matching_panels
                .iter()
                .map(|panel| panel.read(cx).editor.clone())
                .collect::<Vec<_>>();
            assert_eq!(window.find_all_by_label("Source editor").len(), 2);
            window.focus(&editors[0].focus_handle(cx), cx);
            window.render_frame(cx);
            assert_eq!(
                window.find_all_by_label("Source editor")[0].focused(),
                Some(true)
            );
            editors
        })
        .unwrap();

    let os = cx.read(|cx| cx.platform_info().os);
    for character in " // 😀".chars() {
        let text = character.to_string();
        let mut key = Keystroke::parse_with_os(&text, os).unwrap();
        key.key_char = Some(text);
        cx.dispatch_keystroke(window_handle.into(), key);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx)
        })
        .unwrap();
    }

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let text = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .text
            .clone();
        assert_ne!(text, initial);
        assert!(text.contains("😀"));
        assert_eq!(editors[0].read(cx).value().as_ref(), text);
        assert_eq!(editors[1].read(cx).value().as_ref(), text);
        assert!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(file)
                .unwrap()
                .dirty
        );

        let duplicate_id = shell
            .read(cx)
            .editor_panels
            .iter()
            .filter(|entry| entry.panel.read(cx).file == file)
            .last()
            .unwrap()
            .panel
            .entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(duplicate_id, window, cx)
        });
        assert_eq!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .filter(|entry| entry.panel.read(cx).file == file)
                .count(),
            1
        );

        shell.update(cx, |shell, cx| {
            shell.on_split_editor_right(&SplitEditorRight, window, cx);
        });
        window.render_frame(cx);
        let matching_panels = shell
            .read(cx)
            .editor_panels
            .iter()
            .filter(|entry| entry.panel.read(cx).file == file)
            .map(|entry| PanelId::from(entry.panel.entity_id()))
            .collect::<Vec<_>>();
        assert_eq!(matching_panels.len(), 2);
        let dock_area = shell.read(cx).dock_area.clone();
        let target_node = dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .find_panel_node(matching_panels[0])
            .unwrap();
        dock_area.update(cx, |area, cx| {
            area.move_panel(
                matching_panels[1],
                InsertTarget::Split {
                    node: target_node,
                    placement: Placement::Bottom,
                    size: None,
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert!(has_split_axis(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .unwrap()
                .root(),
            Axis::Vertical,
            &matching_panels
        ));

        let duplicate_id = shell
            .read(cx)
            .editor_panels
            .iter()
            .filter(|entry| entry.panel.read(cx).file == file)
            .last()
            .unwrap()
            .panel
            .entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_editor_panel(duplicate_id, window, cx)
        });
        assert_eq!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .filter(|entry| entry.panel.read(cx).file == file)
                .count(),
            1
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn closing_all_file_tabs_restores_placeholder_and_reopening_replaces_it(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let file = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let documents = shell.read(cx).shared.documents.borrow();
            documents
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .unwrap()
                .id
        })
        .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(shell.read(cx).editor_panels.len(), 1);
        assert!(window.find(format!("editor-tab-{}", file.0)).visible());
        let panel_id = shell.read(cx).editor_panels[0].panel.entity_id().as_u64();
        window.click(("close-tab", panel_id), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).editor_panels.is_empty());
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), None);
        let empty_id = PanelId::from(shell.read(cx).empty_editor_panel.entity_id());
        assert!(shell.read(cx).dock_area.read(cx).panel(empty_id).is_some());
        window.click(format!("project-file-{}", file.0), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(shell.read(cx).editor_panels.len(), 1);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file));
        let empty_id = PanelId::from(shell.read(cx).empty_editor_panel.entity_id());
        assert!(shell.read(cx).dock_area.read(cx).panel(empty_id).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn moving_and_splitting_editor_tabs_preserves_project_panel_width(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (first_file, second_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let documents = shell.read(cx).shared.documents.borrow();
            let mut ids = documents
                .iter()
                .filter(|document| {
                    document.language == Language::Lucid
                        && !document
                            .path
                            .to_string_lossy()
                            .starts_with("alchitry-component:")
                })
                .map(|document| document.id);
            (ids.next().unwrap(), ids.next().unwrap())
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let initial_project_width = window.find("project-region").bounds().size.width;
        assert_eq!(initial_project_width, px(260.));

        window.click(format!("project-file-{}", second_file.0), cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("project-region").bounds().size.width,
            initial_project_width
        );

        let first_panel_id = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == first_file)
            .map(|entry| PanelId::from(entry.panel.entity_id()))
            .unwrap();
        let second_panel_id = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == second_file)
            .map(|entry| PanelId::from(entry.panel.entity_id()))
            .unwrap();

        let dock_area = shell.read(cx).dock_area.clone();
        let target_node = dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .find_panel_node(first_panel_id)
            .unwrap();

        // Split side-by-side (Right) and then rearrange top-and-bottom (Bottom) and back.
        dock_area.update(cx, |area, cx| {
            area.move_panel(
                second_panel_id,
                InsertTarget::Split {
                    node: target_node,
                    placement: Placement::Right,
                    size: None,
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("project-region").bounds().size.width,
            initial_project_width
        );
        assert!(has_split_axis(
            dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .unwrap()
                .root(),
            Axis::Horizontal,
            &[first_panel_id, second_panel_id]
        ));

        let first_node = dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .find_panel_node(first_panel_id)
            .unwrap();
        dock_area.update(cx, |area, cx| {
            area.move_panel(
                second_panel_id,
                InsertTarget::Split {
                    node: first_node,
                    placement: Placement::Bottom,
                    size: None,
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("project-region").bounds().size.width,
            initial_project_width
        );
        assert!(has_split_axis(
            dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .unwrap()
                .root(),
            Axis::Vertical,
            &[first_panel_id, second_panel_id]
        ));

        let first_node = dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .find_panel_node(first_panel_id)
            .unwrap();
        dock_area.update(cx, |area, cx| {
            area.move_panel(
                second_panel_id,
                InsertTarget::Tabs {
                    node: first_node,
                    ix: None,
                    activate: true,
                },
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("project-region").bounds().size.width,
            initial_project_width
        );
        let editor_width = dock_area.read(cx).bounds().size.width;
        assert!(
            editor_width > px(1000.),
            "editor width was {editor_width:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_and_summary_tabs_hide_zoom_and_close_menus(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let second_file = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let active = *shell.read(cx).shared.active_file.borrow();
            let documents = shell.read(cx).shared.documents.borrow();
            documents
                .iter()
                .find(|document| {
                    document.language == Language::Lucid
                        && !document
                            .path
                            .to_string_lossy()
                            .starts_with("alchitry-component:")
                        && Some(document.id) != active
                })
                .unwrap()
                .id
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);

        let shell_read = shell.read(cx);
        let editor_panel = &shell_read.editor_panels[0].panel;
        assert!(!editor_panel.read(cx).closable(cx));
        assert!(!editor_panel.read(cx).zoomable(cx));
        assert!(editor_panel.read(cx).zoom_control(cx).is_none());

        let summary_panel = &shell_read.summary_panel;
        assert!(!summary_panel.read(cx).closable(cx));
        assert!(!summary_panel.read(cx).zoomable(cx));
        assert!(summary_panel.read(cx).zoom_control(cx).is_none());

        let output_panel = &shell_read.output_panel;
        assert!(!output_panel.read(cx).closable(cx));
        assert!(!output_panel.read(cx).zoomable(cx));
        assert!(output_panel.read(cx).zoom_control(cx).is_none());

        let project_panel = &shell_read.project_panel;
        assert!(!project_panel.read(cx).closable(cx));
        assert!(!project_panel.read(cx).zoomable(cx));
        assert!(project_panel.read(cx).zoom_control(cx).is_none());
    })
    .unwrap();

    let mut visual = VisualTestContext::from_window(window_handle.into(), cx);
    assert!(visual.debug_bounds("dock-tab-bar-menu-button").is_none());
    assert!(visual.debug_bounds("dock-tab-bar-zoom-control").is_none());

    cx.update_window(window_handle.into(), |_, window, cx| {
        // Open a second editor tab and switch the output dock to Project Summary.
        window.click(format!("project-file-{}", second_file.0), cx);
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| area.select_panel(summary_id, window, cx));
        window.render_frame(cx);

        assert_eq!(shell.read(cx).editor_panels.len(), 2);
    })
    .unwrap();

    assert!(visual.debug_bounds("dock-tab-0").is_some());
    assert!(visual.debug_bounds("dock-tab-bar-menu-button").is_none());
    assert!(visual.debug_bounds("dock-tab-bar-zoom-control").is_none());

    cx.update_window(window_handle.into(), |_, window, _| {
        let tab_panels = window.find_all("tab-panel");
        let empty_spaces = window.find_all("tab-bar-empty-space");
        assert_eq!(tab_panels.len(), 2);
        assert_eq!(empty_spaces.len(), 2);
        for (panel, empty_space) in tab_panels.iter().zip(empty_spaces.iter()) {
            let gap = panel.bounds().right() - empty_space.bounds().right();
            assert!(
                gap <= px(2.),
                "expected no trailing empty suffix box in tab bar, right gap was {gap:?}"
            );
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn dock_tabs_scale_with_theme_font_size(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);

    let (font_size, title, label, close, tab) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            window.render_frame(cx);

            let font_size = cx.theme().font_size;
            let panel = &shell.read(cx).editor_panels[0].panel;
            let file = panel.read(cx).file;
            let title = window.find(format!("editor-tab-{}", file.0)).bounds();
            let label = window.find(format!("editor-tab-label-{}", file.0)).bounds();
            let close = window
                .find(("close-tab", panel.entity_id().as_u64()))
                .bounds();
            let tab = window
                .find_all(("dock-tab", 0_usize))
                .into_iter()
                .find(|candidate| {
                    title.left() >= candidate.bounds().left()
                        && title.right() <= candidate.bounds().right()
                        && title.top() >= candidate.bounds().top()
                        && title.bottom() <= candidate.bounds().bottom()
                })
                .expect("editor title should be contained by its dock tab")
                .bounds();
            (font_size, title, label, close, tab)
        })
        .unwrap();

    assert!(
        (tab.size.height - font_size * 2.25).abs() <= px(0.5),
        "tab height {:?} did not scale with font size {:?}",
        tab.size.height,
        font_size
    );
    for content in [title, close] {
        assert!(
            content.left() >= tab.left() && content.right() <= tab.right(),
            "content {content:?} escaped tab {tab:?} horizontally"
        );
        assert!(
            content.top() >= tab.top() && content.bottom() <= tab.bottom(),
            "content {content:?} escaped tab {tab:?} vertically"
        );
    }
    assert!(
        (title.center().y - tab.center().y).abs() <= px(1.),
        "tab title {title:?} is not vertically centred in tab {tab:?}"
    );
    assert_eq!(
        close.size.width, close.size.height,
        "tab close button {close:?} should be square so its hover fill is a circle"
    );
    let label_to_close = close.left() - label.right();
    let close_to_tab_edge = tab.right() - close.right();
    assert!(
        (label_to_close - close_to_tab_edge).abs() <= px(0.5),
        "expected even horizontal spacing around close button: label gap {label_to_close:?}, edge gap {close_to_tab_edge:?}"
    );

    cx.update(|cx| {
        gpui_kit::component::Theme::update(cx, |theme| theme.font_size = px(16.));
    });
    let tab = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let file = shell.read(cx).editor_panels[0].panel.read(cx).file;
            let title = window.find(format!("editor-tab-{}", file.0)).bounds();
            window
                .find_all(("dock-tab", 0_usize))
                .into_iter()
                .find(|candidate| {
                    title.left() >= candidate.bounds().left()
                        && title.right() <= candidate.bounds().right()
                        && title.top() >= candidate.bounds().top()
                        && title.bottom() <= candidate.bounds().bottom()
                })
                .expect("editor title should be contained by its dock tab")
                .bounds()
        })
        .unwrap();
    assert!(
        (tab.size.height - px(36.)).abs() <= px(0.5),
        "expected 36px tab at a 16px theme font, got {:?}",
        tab.size.height
    );
}

#[gpui_kit::test]
fn editor_tabs_switch_on_click_and_reorder_by_drag(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (first_file, second_file, first_panel_id, second_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx);
            });
            let files: Vec<_> = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| document.language == Language::Lucid && !document.read_only)
                .map(|document| document.id)
                .take(2)
                .collect();
            assert_eq!(files.len(), 2);
            let (first_file, second_file) = (files[0], files[1]);
            shell.update(cx, |shell, cx| {
                shell.open_file(first_file, window, cx).unwrap();
                shell.open_file(second_file, window, cx).unwrap();
            });
            window.render_frame(cx);

            let first_panel_id = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == first_file)
                .map(|entry| PanelId::from(entry.panel.entity_id()))
                .unwrap();
            let second_panel_id = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == second_file)
                .map(|entry| PanelId::from(entry.panel.entity_id()))
                .unwrap();
            let group_panels = tab_group_panels(
                shell
                    .read(cx)
                    .dock_area
                    .read(cx)
                    .layout(DockPlacement::Center)
                    .unwrap()
                    .root(),
                first_panel_id,
            )
            .unwrap();
            assert_eq!(group_panels, vec![first_panel_id, second_panel_id]);
            assert_eq!(
                *shell.read(cx).shared.active_file.borrow(),
                Some(second_file)
            );

            window.click(format!("editor-tab-{}", first_file.0), cx);
            (first_file, second_file, first_panel_id, second_panel_id)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(first_file)
        );
        window.click(format!("editor-tab-{}", second_file.0), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(second_file)
        );
        window.render_frame(cx);
        let first_bounds = window.find(format!("editor-tab-{}", first_file.0)).bounds();
        let second_bounds = window
            .find(format!("editor-tab-{}", second_file.0))
            .bounds();
        let from = second_bounds.center();
        let to = first_bounds.center();
        window.pointer_down(from, MouseButton::Left, cx);
        window.pointer_move(
            gpui_kit::point(from.x - px(10.), from.y),
            Some(MouseButton::Left),
            cx,
        );
        window.pointer_move(to, Some(MouseButton::Left), cx);
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, _window, cx| {
        let group_panels = tab_group_panels(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .unwrap()
                .root(),
            first_panel_id,
        )
        .unwrap();
        assert_eq!(group_panels, vec![second_panel_id, first_panel_id]);
    })
    .unwrap();
}
