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
    double_click, fast_click, fast_press, has_split_axis, open_project_for_ui_test, project,
    tab_group_panels, workspace,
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
                    | SavedTab::HardwareDebugger
                    | SavedTab::Simulation
                    | SavedTab::PinPlanner
                    | SavedTab::TimingAnalyzer => None,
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
            double_click(window, format!("project-file-{}", file.0), cx);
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
        fast_click(window, ("close-tab", panel_id), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).editor_panels.is_empty());
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), None);
        let empty_id = PanelId::from(shell.read(cx).empty_editor_panel.entity_id());
        assert!(shell.read(cx).dock_area.read(cx).panel(empty_id).is_some());
        double_click(window, format!("project-file-{}", file.0), cx);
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

        double_click(window, format!("project-file-{}", second_file.0), cx);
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
        double_click(window, format!("project-file-{}", second_file.0), cx);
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

            fast_click(window, format!("editor-tab-{}", first_file.0), cx);
            (first_file, second_file, first_panel_id, second_panel_id)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(first_file)
        );
        fast_click(window, format!("editor-tab-{}", second_file.0), cx);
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

fn right_click_panel_tab(
    window: &mut gpui_kit::Window,
    panel_id: gpui_kit::EntityId,
    cx: &mut gpui_kit::App,
) {
    window.render_frame(cx);
    let pos = window
        .find(("close-tab", panel_id.as_u64()))
        .bounds()
        .center();
    window.pointer_move(pos, None, cx);
    window.render_frame(cx);
    window.pointer_down(pos, MouseButton::Right, cx);
    window.pointer_up(pos, MouseButton::Right, cx);
}

fn find_popup_menu_item(window: &gpui_kit::Window, label: &str) -> gpui_kit::test::ElementSnapshot {
    window
        .find_all_by_label(label)
        .into_iter()
        .find(|el| {
            el.path()
                .iter()
                .any(|segment| *segment == gpui_kit::ElementId::Name("popup-menu".into()))
        })
        .unwrap_or_else(|| panic!("expected popup-menu item labeled {label:?}"))
}

fn click_menu_item(
    window_handle: gpui_kit::WindowHandle<gpui_kit::base::Root>,
    label: &str,
    cx: &mut TestAppContext,
) {
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let pos = find_popup_menu_item(window, label).bounds().center();
        window.pointer_move(pos, None, cx);
        window.render_frame(cx);
        window.pointer_down(pos, MouseButton::Left, cx);
        window.pointer_up(pos, MouseButton::Left, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn tab_context_menu_close_actions_only_affect_target_tab_group(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    for name in ["alpha", "beta", "gamma", "delta"] {
        create_project_file(
            &path,
            format!("source/{name}.luc"),
            NewFileKind::Lucid,
            &format!("module {name} () {{\n}}\n"),
        )
        .unwrap();
    }
    let (window_handle, shell) = super::support::workspace_at_width(cx, 2200.);
    let (files, left_panels, right_panels, serial_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx);
            });
            let mut files: Vec<_> = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|doc| {
                    doc.language == Language::Lucid
                        && !doc.read_only
                        && !doc
                            .path
                            .to_string_lossy()
                            .starts_with("alchitry-component:")
                })
                .map(|doc| {
                    (
                        doc.path.file_name().unwrap().to_string_lossy().into_owned(),
                        doc.id,
                    )
                })
                .collect();
            files.sort_by(|a, b| a.0.cmp(&b.0));
            let file_by_name = |name: &str| {
                files
                    .iter()
                    .find(|(file_name, _)| file_name == name)
                    .unwrap_or_else(|| panic!("missing file {name}"))
                    .1
            };
            let top = file_by_name("alchitry_top.luc");
            let alpha = file_by_name("alpha.luc");
            let beta = file_by_name("beta.luc");
            let gamma = file_by_name("gamma.luc");
            let delta = file_by_name("delta.luc");

            // Open top, alpha, beta, gamma, delta, and a Serial Terminal in the left group.
            let (left_top, left_alpha, left_beta, left_gamma, left_delta, serial_id) = shell
                .update(cx, |shell, cx| {
                    let top_p = shell.open_file(top, window, cx).unwrap().entity_id();
                    let alpha_p = shell.open_file(alpha, window, cx).unwrap().entity_id();
                    let beta_p = shell.open_file(beta, window, cx).unwrap().entity_id();
                    let gamma_p = shell.open_file(gamma, window, cx).unwrap().entity_id();
                    let delta_p = shell.open_file(delta, window, cx).unwrap().entity_id();
                    shell.open_serial_terminal(window, cx);
                    let serial_p = shell.serial_terminals[0].entity_id();
                    (top_p, alpha_p, beta_p, gamma_p, delta_p, serial_p)
                });
            window.render_frame(cx);

            // Split top.luc into a right split and also place a duplicate alpha.luc tab there.
            let (right_top, right_alpha) = shell.update(cx, |shell, cx| {
                shell.open_file(top, window, cx).unwrap();
                shell.on_split_editor_right(&SplitEditorRight, window, cx);
                let right_top_p = shell
                    .editor_panels
                    .iter()
                    .rev()
                    .find(|entry| entry.panel.read(cx).file == top)
                    .unwrap()
                    .panel
                    .entity_id();

                // Focus left_alpha, split it right to create a second alpha panel, then move it
                // into right_top's tab group.
                let left_alpha_editor = shell
                    .editor_panels
                    .iter()
                    .find(|entry| entry.panel.entity_id() == left_alpha)
                    .unwrap()
                    .panel
                    .read(cx)
                    .editor
                    .clone();
                left_alpha_editor.focus_handle(cx).focus(window, cx);
                shell.on_split_editor_right(&SplitEditorRight, window, cx);
                let right_alpha_p = shell
                    .editor_panels
                    .iter()
                    .rev()
                    .find(|entry| entry.panel.read(cx).file == alpha)
                    .unwrap()
                    .panel
                    .entity_id();
                let right_node = shell
                    .dock_area
                    .read(cx)
                    .layout(DockPlacement::Center)
                    .unwrap()
                    .find_panel_node(PanelId::from(right_top_p))
                    .unwrap();
                shell.dock_area.update(cx, |area, cx| {
                    area.move_panel(
                        PanelId::from(right_alpha_p),
                        InsertTarget::Tabs {
                            node: right_node,
                            ix: None,
                            activate: false,
                        },
                        window,
                        cx,
                    );
                });
                (right_top_p, right_alpha_p)
            });
            window.render_frame(cx);

            let left_ids = vec![left_top, left_alpha, left_beta, left_gamma, left_delta];
            let right_ids = vec![right_top, right_alpha];
            (
                (top, alpha, beta, gamma, delta),
                left_ids,
                right_ids,
                serial_id,
            )
        })
        .unwrap();

    let (_top, _alpha, _beta, _gamma, delta) = files;
    let [left_top, left_alpha, left_beta, left_gamma, left_delta] = left_panels[..] else {
        unreachable!()
    };
    let [right_top, right_alpha] = right_panels[..] else {
        unreachable!()
    };
    let expected_right = vec![PanelId::from(right_top), PanelId::from(right_alpha)];

    // 1. Right-click the leftmost tab in the left split: "Close Tabs to the Left" must be disabled.
    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, left_top, cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(find_popup_menu_item(window, "Close").disabled(), Some(true));
        assert_ne!(
            find_popup_menu_item(window, "Close Other Tabs").disabled(),
            Some(true)
        );
        assert_ne!(
            find_popup_menu_item(window, "Close All Tabs").disabled(),
            Some(true)
        );
        assert_eq!(
            find_popup_menu_item(window, "Close Tabs to the Left").disabled(),
            Some(true)
        );
        assert_ne!(
            find_popup_menu_item(window, "Close Tabs to the Right").disabled(),
            Some(true)
        );
        fast_press(window, "escape", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("popup-menu").is_none(),
            "expected Escape to dismiss the tab context menu"
        );
    })
    .unwrap();

    // 2. Right-click left_beta (middle tab) and click "Close Tabs to the Left".
    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, left_beta, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for label in [
            "Close",
            "Close Other Tabs",
            "Close All Tabs",
            "Close Tabs to the Left",
            "Close Tabs to the Right",
        ] {
            assert_ne!(
                find_popup_menu_item(window, label).disabled(),
                Some(true),
                "expected {label:?} to be enabled on a middle tab"
            );
        }
    })
    .unwrap();
    click_menu_item(window_handle, "Close Tabs to the Left", cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let root = shell
            .read(cx)
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .root();
        assert_eq!(
            tab_group_panels(root, PanelId::from(left_beta)),
            Some(vec![
                PanelId::from(left_beta),
                PanelId::from(left_gamma),
                PanelId::from(left_delta),
                PanelId::from(serial_panel_id),
            ])
        );
        assert_eq!(
            tab_group_panels(root, PanelId::from(right_top)),
            Some(expected_right.clone())
        );
        assert!(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .panel(PanelId::from(left_top))
                .is_none()
        );
        assert!(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .panel(PanelId::from(left_alpha))
                .is_none()
        );
    })
    .unwrap();

    // 3. Right-click left_gamma and click "Close Tabs to the Right" (closes left_delta + Serial Terminal).
    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, left_gamma, cx);
    })
    .unwrap();
    cx.run_until_parked();
    click_menu_item(window_handle, "Close Tabs to the Right", cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let root = shell
            .read(cx)
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .root();
        assert_eq!(
            tab_group_panels(root, PanelId::from(left_beta)),
            Some(vec![PanelId::from(left_beta), PanelId::from(left_gamma)])
        );
        assert_eq!(
            tab_group_panels(root, PanelId::from(right_top)),
            Some(expected_right.clone())
        );
        assert!(shell.read(cx).serial_terminals.is_empty());
    })
    .unwrap();

    // 4. Re-open delta.luc in the left group, then right-click left_gamma and click "Close".
    let reopened_delta = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let panel = shell.update(cx, |shell, cx| {
                // Focus left_beta first so open_file targets the left split.
                let left_beta_editor = shell
                    .editor_panels
                    .iter()
                    .find(|entry| entry.panel.entity_id() == left_beta)
                    .unwrap()
                    .panel
                    .read(cx)
                    .editor
                    .clone();
                left_beta_editor.focus_handle(cx).focus(window, cx);
                shell.open_file(delta, window, cx).unwrap().entity_id()
            });
            window.render_frame(cx);
            panel
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, left_gamma, cx);
    })
    .unwrap();
    cx.run_until_parked();
    click_menu_item(window_handle, "Close", cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let root = shell
            .read(cx)
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .root();
        assert_eq!(
            tab_group_panels(root, PanelId::from(left_beta)),
            Some(vec![
                PanelId::from(left_beta),
                PanelId::from(reopened_delta)
            ])
        );
        assert_eq!(
            tab_group_panels(root, PanelId::from(right_top)),
            Some(expected_right.clone())
        );
    })
    .unwrap();

    // 5. Right-click reopened_delta (rightmost tab): "Close Tabs to the Right" disabled; click "Close Other Tabs".
    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, reopened_delta, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(
            find_popup_menu_item(window, "Close Tabs to the Left").disabled(),
            Some(true)
        );
        assert_eq!(
            find_popup_menu_item(window, "Close Tabs to the Right").disabled(),
            Some(true)
        );
    })
    .unwrap();
    click_menu_item(window_handle, "Close Other Tabs", cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let root = shell
            .read(cx)
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .root();
        assert_eq!(
            tab_group_panels(root, PanelId::from(reopened_delta)),
            Some(vec![PanelId::from(reopened_delta)])
        );
        assert_eq!(
            tab_group_panels(root, PanelId::from(right_top)),
            Some(expected_right.clone())
        );
    })
    .unwrap();

    // 6. Right-click sole tab in left split: Others/Left/Right disabled; click "Close All Tabs".
    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, reopened_delta, cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(find_popup_menu_item(window, "Close").disabled(), Some(true));
        assert_eq!(
            find_popup_menu_item(window, "Close Other Tabs").disabled(),
            Some(true)
        );
        assert_ne!(
            find_popup_menu_item(window, "Close All Tabs").disabled(),
            Some(true)
        );
        assert_eq!(
            find_popup_menu_item(window, "Close Tabs to the Left").disabled(),
            Some(true)
        );
        assert_eq!(
            find_popup_menu_item(window, "Close Tabs to the Right").disabled(),
            Some(true)
        );
    })
    .unwrap();
    click_menu_item(window_handle, "Close All Tabs", cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let root = shell
            .read(cx)
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .unwrap()
            .root();
        // Left split collapsed; right split remained intact and no placeholder appeared.
        assert_eq!(
            tab_group_panels(root, PanelId::from(right_top)),
            Some(expected_right.clone())
        );
        assert!(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .panel(PanelId::from(reopened_delta))
                .is_none()
        );
        let empty_id = PanelId::from(shell.read(cx).empty_editor_panel.entity_id());
        assert!(shell.read(cx).dock_area.read(cx).panel(empty_id).is_none());
    })
    .unwrap();

    // 7. "Close All Tabs" on the last remaining tab group restores EmptyEditorPanel.
    cx.update_window(window_handle.into(), |_, window, cx| {
        right_click_panel_tab(window, right_top, cx);
    })
    .unwrap();
    cx.run_until_parked();
    click_menu_item(window_handle, "Close All Tabs", cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).editor_panels.is_empty());
        let empty_id = PanelId::from(shell.read(cx).empty_editor_panel.entity_id());
        assert!(shell.read(cx).dock_area.read(cx).panel(empty_id).is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn non_closable_tabs_do_not_open_tab_context_menu(cx: &mut TestAppContext) {
    let (window_handle, _shell) = workspace(cx);

    // Fresh workspace has two dock-tab-0 elements: EmptyEditorPanel ("No File Open")
    // and Project Summary (in output_dock_area). Neither should open a tab context menu.
    let tab_centers = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let tabs = window.find_all(("dock-tab", 0_usize));
            assert_eq!(tabs.len(), 2);
            tabs.into_iter()
                .map(|tab| tab.bounds().center())
                .collect::<Vec<_>>()
        })
        .unwrap();

    for center in tab_centers {
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(center, None, cx);
            window.render_frame(cx);
            window.pointer_down(center, MouseButton::Right, cx);
            window.pointer_up(center, MouseButton::Right, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("popup-menu").is_none(),
                "non-closable tab should not open a context menu"
            );
            assert!(window.try_find_by_label("Close All Tabs").is_none());
        })
        .unwrap();
    }
}

#[gpui_kit::test]
fn projects_retain_independent_ide_layout_state_in_workspace_json(cx: &mut TestAppContext) {
    let (_dir_a, path_a) = project();
    let root_a = path_a.parent().unwrap().to_path_buf();
    create_project_file(
        &path_a,
        "source/helper_a.luc",
        NewFileKind::Lucid,
        "module helper_a () {\n}\n",
    )
    .unwrap();

    let (_dir_b, path_b) = project();
    let root_b = path_b.parent().unwrap().to_path_buf();

    let (window_handle, shell) = workspace(cx);

    // Open Project A, customize panel sizes and split editors.
    let helper_a_path = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path_a.clone(), window, cx);
            });
            window.render_frame(cx);

            let (helper_id, helper_path) = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path.ends_with("helper_a.luc"))
                .map(|doc| (doc.id, doc.path.clone()))
                .expect("helper_a.luc should be loaded");

            shell.update(cx, |shell, cx| {
                shell.open_file(helper_id, window, cx);
                shell.on_split_editor_right(&SplitEditorRight, window, cx);
            });
            window.render_frame(cx);

            let horiz = shell.read(cx).horizontal_resizable.clone();
            let vert = shell.read(cx).vertical_resizable.clone();
            horiz.update(cx, |state, cx| {
                state.resize_panel(0, px(340.), window, cx);
            });
            vert.update(cx, |state, cx| {
                state.resize_panel(1, px(180.), window, cx);
            });
            window.render_frame(cx);
            helper_path
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let ws_a_path = crate::services::settings::project_workspace_path(&root_a);
        assert_eq!(ws_a_path, root_a.join("workspace.json"));
        assert!(ws_a_path.is_file(), "Project A should write workspace.json");

        // Switch to Project B (fresh project): must reset to defaults, not leak Project A's layout.
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path_b.clone(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let proj_b_width = window.find("project-region").bounds().size.width;
        assert!(
            (f32::from(proj_b_width) - 260.).abs() <= 2.0,
            "Project B should start at default project panel width (260px), got {proj_b_width:?}"
        );
        let layout_b = shell
            .read(cx)
            .capture_editor_layout(cx)
            .expect("Project B should have an editor layout");
        assert_eq!(saved_tab_groups(&layout_b.center).len(), 1);

        // Customize Project B with a narrower project panel and Serial Terminal tab.
        let horiz = shell.read(cx).horizontal_resizable.clone();
        horiz.update(cx, |state, cx| {
            state.resize_panel(0, px(210.), window, cx);
        });
        shell.update(cx, |shell, cx| {
            shell.open_serial_terminal(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Switch back to Project A: must restore Project A's panel sizes and split editor tabs.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            crate::services::settings::project_workspace_path(&root_b).is_file(),
            "Project B should write workspace.json"
        );
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path_a.clone(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let restored_a_width = window.find("project-region").bounds().size.width;
        assert!(
            (f32::from(restored_a_width) - 340.).abs() <= 2.0,
            "Project A should restore its saved project panel width (340px), got {restored_a_width:?}"
        );
        let restored_a_output_height = shell
            .read(cx)
            .workspace_layout
            .output_panel_height
            .expect("Project A output panel height should be restored");
        assert!(
            (restored_a_output_height - 180.).abs() <= 2.0,
            "Project A should restore output panel height (180px), got {restored_a_output_height}"
        );
        let restored_a_layout = shell
            .read(cx)
            .capture_editor_layout(cx)
            .expect("Project A layout should be restored");
        assert_eq!(saved_tab_groups(&restored_a_layout.center).len(), 2);
        assert_eq!(
            restored_a_layout.active_file.as_deref(),
            Some(helper_a_path.as_path())
        );
        assert!(shell.read(cx).serial_terminals.is_empty());

        // Switch back to Project B: must restore Project B's narrower panel and Serial Terminal tab.
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path_b.clone(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let restored_b_width = window.find("project-region").bounds().size.width;
        assert!(
            (f32::from(restored_b_width) - 210.).abs() <= 2.0,
            "Project B should restore its saved project panel width (210px), got {restored_b_width:?}"
        );
        assert_eq!(shell.read(cx).serial_terminals.len(), 1);
    })
    .unwrap();
}
