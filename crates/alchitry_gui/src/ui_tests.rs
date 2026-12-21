use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_boards::Board;
use gpui_kit::{
    AppContext, Axis, Context, Entity, EntityInputHandler, Focusable, Keystroke, MouseButton,
    TestAppContext, VisualTestContext, WindowHandle,
    base::{Placement, Root},
    component::{
        ActiveTheme,
        dock::{BasePanel, DockPlacement, InsertTarget, PaneNode, PaneRef, Panel, PanelId},
    },
    px, size,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};

use crate::{
    jobs::{JobEvent, JobHandle},
    language,
    project::ProjectSession,
    settings::{EditorLayout, SavedPane, SavedTab, ScrollbarStyle, SettingsStore, ThemeMode},
    ui::svg_image::{SvgSource, device_size_for_test, raster_cache_contains},
    workspace::{BuildState, SplitEditorRight, WorkspaceShell, code_gutter_style},
};
use alchitry_boards::BOARD_DISPLAY_ORDER;
use alchitry_build::{ResourceUsage, TimingSummary, UtilizationSummary};
use alchitry_library::list_templates;
use alchitry_project::{Language, NewFileKind, create_project_file, set_project_board};
use lsp_types::{Position, Range, ShowDocumentParams};

struct TestDirectory(PathBuf);

impl TestDirectory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "alchitry-gui-ui-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn workspace(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<WorkspaceShell>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        language::theme::LabsTheme::dark().apply(cx);
        crate::workspace::register_keybindings(cx);
    });
    workspace_with_width(cx, 1400.)
}

fn workspace_with_width(
    cx: &mut TestAppContext,
    width: f32,
) -> (WindowHandle<Root>, Entity<WorkspaceShell>) {
    let mut shell = None;
    let window = cx.open_window(
        size(px(width), px(900.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| WorkspaceShell::new(window, cx));
            shell = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    (window, shell.unwrap())
}

fn project() -> (TestDirectory, PathBuf) {
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
        .unwrap();
    let session = ProjectSession::create(
        &template,
        "Harness Project",
        template.compatible_boards[0],
        directory.0.join("project"),
    )
    .unwrap();
    (directory, session.info.path.clone())
}

fn open_project_for_ui_test(
    shell: &mut WorkspaceShell,
    path: PathBuf,
    window: &mut gpui_kit::Window,
    cx: &mut Context<WorkspaceShell>,
) {
    let mut session = ProjectSession::open(path).unwrap();
    // The deterministic GPUI scheduler cannot be woken from the real analysis
    // thread. Other tests cover analysis events; these tests exercise the UI.
    drop(session.analysis.take_events());
    shell.set_session(session, window, cx);
}

#[gpui_kit::test]
fn editor_changes_autosave_after_the_debounce_delay(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor, initial_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let (file, editor) = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let panel = shell.open_file(file, window, cx).unwrap();
                (file, panel.read(cx).editor.clone())
            });
            window.render_frame(cx);
            let initial_text = editor.read(cx).text().to_string();
            (file, editor, initial_text)
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(
                Some(initial_text.len()..initial_text.len()),
                "// autosaved\n",
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(file)
                .unwrap()
                .dirty
        )
    });

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    cx.update(|cx| {
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert!(!document.dirty);
        assert_eq!(fs::read_to_string(top_path).unwrap(), document.text);
    });
}

#[gpui_kit::test]
fn reloading_external_changes_updates_open_editor_text(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, editor) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let file = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap()
                    .id;
                let panel = shell.open_file(file, window, cx).unwrap();
                (file, panel.read(cx).editor.clone())
            })
        })
        .unwrap();
    let external_text = "module externally_updated () {}\n";
    fs::write(&top_path, external_text).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            shell.check_external_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("external-change confirmation should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(document.text, external_text);
        assert!(!document.dirty);
        assert_eq!(editor.read(cx).text().to_string(), external_text);
        assert_eq!(fs::read_to_string(top_path).unwrap(), external_text);
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}

#[gpui_kit::test]
fn keeping_editor_changes_overwrites_external_changes_from_confirmation(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);
    let (file, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                let documents = shell.shared.documents.borrow();
                let document = documents
                    .iter()
                    .find(|document| document.path == top_path)
                    .unwrap();
                (document.id, document.text.clone())
            })
        })
        .unwrap();
    let editor_text = format!("{original_text}// editor version\n");
    let external_text = "module external_version () {}\n";
    fs::write(&top_path, external_text).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.activate_window();
        shell.update(cx, |shell, cx| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(file, editor_text.clone())
            );
            shell.check_external_changes(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("external-change confirmation should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        let document = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(file)
            .unwrap()
            .clone();
        assert_eq!(document.text, editor_text);
        assert!(!document.dirty);
        assert_eq!(fs::read_to_string(top_path).unwrap(), editor_text);
        assert_eq!(shell.read(cx).dialog_window, None);
    });
}

#[gpui_kit::test]
fn build_toolbar_button_is_replaced_by_cancel_while_a_job_runs(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    let initial_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(initial_buttons.0);
    assert!(!initial_buttons.1);

    let running_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.launch_job(job, "Test job", window, cx);
            });
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(!running_buttons.0);
    assert!(running_buttons.1);

    sender
        .send_blocking(JobEvent::Finished {
            message: "Test job complete".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();
    let finished_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(finished_buttons.0);
    assert!(!finished_buttons.1);
}

fn ram_button_visible_for_board(cx: &mut TestAppContext, board: Board) -> bool {
    let (_directory, path) = project();
    set_project_board(&path, board).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path, window, cx)
        });
        window.render_frame(cx);
        window.try_find("load-ram").is_some_and(|button| {
            let size = button.bounds().size;
            size.width > px(0.) && size.height > px(0.)
        })
    })
    .unwrap()
}

#[gpui_kit::test]
fn ram_toolbar_button_is_hidden_only_on_boards_without_ram_loading(cx: &mut TestAppContext) {
    assert!(ram_button_visible_for_board(cx, Board::Au));
    assert!(!ram_button_visible_for_board(cx, Board::Cu));
}

#[gpui_kit::test]
fn component_library_toolbar_shows_vivado_options_only_for_artix_boards(cx: &mut TestAppContext) {
    let (_directory, au_project) = project();
    set_project_board(&au_project, Board::Au).unwrap();
    let (au_window, au_shell) = workspace(cx);
    let vivado_options_visible = cx
        .update_window(au_window.into(), |_, window, cx| {
            au_shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, au_project, window, cx)
            });
            window.render_frame(cx);
            window.click("component-library", cx);
            window.render_frame(cx);
            window.find_all_by_label("Component Library").len() >= 2
                && window.try_find_by_label("Vivado IP Catalog").is_some()
                && window
                    .try_find_by_label("Generate MIG Core (DDR)")
                    .is_some()
        })
        .unwrap();
    assert!(vivado_options_visible);

    let (_directory, cu_project) = project();
    set_project_board(&cu_project, Board::Cu).unwrap();
    let (cu_window, cu_shell) = workspace(cx);
    let library_opened_directly = cx
        .update_window(cu_window.into(), |_, window, cx| {
            cu_shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, cu_project, window, cx)
            });
            window.render_frame(cx);
            window.click("component-library", cx);
            cu_shell.read(cx).dialog_window_pending
        })
        .unwrap();
    assert!(library_opened_directly);
}

#[gpui_kit::test]
fn external_vivado_tool_blocks_the_main_window_like_a_dialog(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    shell.update(cx, |shell, _| shell.external_tool_running = true);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();

    shell.update(cx, |shell, _| shell.external_tool_running = false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
}

fn finish_test_build(cx: &mut TestAppContext, success: bool) -> (bool, bool) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
            shell.launch_job(job, "Building project", window, cx);
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
    })
    .unwrap();
    sender
        .send_blocking(JobEvent::BuildReport {
            timing: None,
            utilization: None,
        })
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "Build complete".to_owned(),
            success,
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        (
            window
                .try_find("project-summary-region")
                .is_some_and(|element| element.visible()),
            window
                .try_find("output-region")
                .is_some_and(|element| element.visible()),
        )
    })
    .unwrap()
}

#[gpui_kit::test]
fn successful_build_focuses_project_summary_tab(cx: &mut TestAppContext) {
    let (summary_visible, output_visible) = finish_test_build(cx, true);

    assert!(summary_visible);
    assert!(!output_visible);
}

#[gpui_kit::test]
fn failed_build_keeps_output_tab_focused(cx: &mut TestAppContext) {
    let (summary_visible, output_visible) = finish_test_build(cx, false);

    assert!(!summary_visible);
    assert!(output_visible);
}

fn has_split_axis(node: &PaneNode, target: Axis, panels: &[PanelId]) -> bool {
    match node.kind() {
        PaneRef::Split { axis, children, .. } => {
            (axis == target
                && panels
                    .iter()
                    .all(|panel| children.iter().any(|child| contains_panel(child, *panel))))
                || children
                    .iter()
                    .any(|child| has_split_axis(child, target, panels))
        }
        PaneRef::Tabs { .. } => false,
    }
}

fn contains_panel(node: &PaneNode, target: PanelId) -> bool {
    match node.kind() {
        PaneRef::Tabs { panels, .. } => panels.contains(&target),
        PaneRef::Split { children, .. } => {
            children.iter().any(|child| contains_panel(child, target))
        }
    }
}

fn tab_group_panels(node: &PaneNode, target: PanelId) -> Option<Vec<PanelId>> {
    match node.kind() {
        PaneRef::Tabs { panels, .. } if panels.contains(&target) => Some(panels.to_vec()),
        PaneRef::Tabs { .. } => None,
        PaneRef::Split { children, .. } => children
            .iter()
            .find_map(|child| tab_group_panels(child, target)),
    }
}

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
                    SavedTab::SerialTerminal => None,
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
fn frame_rate_indicator_is_right_aligned_in_the_status_bar(cx: &mut TestAppContext) {
    let (window_handle, _) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let status_bar = window.find("workspace-status-bar").bounds();
        let indicator = window.find("frame-rate-indicator");
        assert!(indicator.visible());
        assert!(indicator.label().unwrap().ends_with(" fps"));
        assert!(status_bar.size.height > px(26.));
        assert!(indicator.bounds().top() >= status_bar.top());
        assert!(indicator.bounds().bottom() <= status_bar.bottom());
        let right_gap = status_bar.right() - indicator.bounds().right();
        assert!(
            right_gap >= px(0.) && right_gap <= px(24.),
            "right gap: {right_gap:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_keeps_long_multiline_status_within_its_bounds(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    let baseline_height = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("workspace-status-bar").bounds().size.height
        })
        .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        // Simulate a build that finished with a long, multi-line message.
        let long = concat!(
            "Build complete · alchitry_core\n",
            "warning: unused signal `err_sig` declared in alchitry_top.luc at line 3\n",
            "warning: width mismatch driving `led[8]` from a 4-bit expression\n",
            "info: mapped 214 LUTs and 98 registers on the target device",
        );
        shell.update(cx, |shell, _| {
            *shell.shared.status.borrow_mut() = long.to_owned();
        });
        window.render_frame(cx);
        let status_bar = window.find("workspace-status-bar").bounds();
        assert!(
            (status_bar.size.height - baseline_height).abs() <= px(0.5),
            "status bar grew with the long status: baseline={baseline_height:?}, now={status_bar:?}"
        );
        let message = window.find("status-bar-message").bounds();
        assert!(
            message.top() >= status_bar.top() && message.bottom() <= status_bar.bottom(),
            "status text escaped the status bar: message={message:?}, bar={status_bar:?}"
        );
        let indicator = window.find("frame-rate-indicator").bounds();
        assert!(
            indicator.top() >= status_bar.top() && indicator.bottom() <= status_bar.bottom(),
            "frame rate indicator escaped the status bar: indicator={indicator:?}, bar={status_bar:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn dialog_titlebar_close_button_matches_main_window(cx: &mut TestAppContext) {
    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    let (main_close_size, main_titlebar_height) = cx
        .update_window(main_window.into(), |_, window, cx| {
            window.render_frame(cx);
            (
                window.find("close-window").bounds().size,
                window.find("title-bar").bounds().size.height,
            )
        })
        .unwrap();
    let (dialog_close_size, dialog_titlebar_height) = cx
        .update_window(dialog_window, |_, window, cx| {
            window.render_frame(cx);
            (
                window
                    .try_find("close-window")
                    .expect("dialog close button should be present")
                    .bounds()
                    .size,
                window.find("title-bar").bounds().size.height,
            )
        })
        .unwrap();
    assert_eq!(dialog_close_size, main_close_size);
    assert_eq!(dialog_titlebar_height, main_titlebar_height);

    cx.update_window(dialog_window, |_, window, cx| {
        window.click("close-window", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn titlebar_logo_fills_the_titlebar_height_as_a_square(cx: &mut TestAppContext) {
    let (window_handle, _) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let title_bar = window.find("title-bar").bounds();
        let logo = window.find("alchitry-logo").bounds();
        assert!(logo.size.height > px(0.));
        assert!(logo.size.height <= title_bar.size.height);
        assert!(
            title_bar.size.height - logo.size.height <= px(2.),
            "logo {logo:?} should fill title bar {title_bar:?}"
        );
        assert_eq!(logo.size.width, logo.size.height);
        assert!(logo.top() >= title_bar.top() && logo.bottom() <= title_bar.bottom());
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let logo = window.find("alchitry-logo").bounds();
        let source =
            SvgSource::from(include_bytes!("../assets/icons/alchitry_icon.svg").as_slice());
        let image_size = size(logo.size.width * 0.8, logo.size.height * 0.8);
        let raster_size = device_size_for_test(image_size, window.scale_factor());
        assert!(raster_cache_contains(&source, raster_size));
    })
    .unwrap();
}

#[gpui_kit::test]
fn titlebar_title_shows_version_and_avoids_buttons(cx: &mut TestAppContext) {
    let (wide_window, _) = workspace(cx);
    cx.update_window(wide_window.into(), |_, window, cx| {
        window.render_frame(cx);
        let title = window.find("titlebar-title").bounds();
        let title_bar = window.find("title-bar").bounds();
        let title_center = title.left() + title.size.width / 2.;
        let title_bar_center = title_bar.left() + title_bar.size.width / 2.;
        assert!(
            (title_center - title_bar_center).abs() <= px(1.),
            "title should be centered in the full title bar: title={title:?}, bar={title_bar:?}"
        );
    })
    .unwrap();

    let (narrow_window, _) = workspace_with_width(cx, 700.);
    cx.update_window(narrow_window.into(), |_, window, cx| {
        window.render_frame(cx);
        let title = window.find("titlebar-title").bounds();
        let settings = window.find("application-menu").bounds();
        let minimize = window.find("minimize-window").bounds();
        assert!(
            title.left() >= settings.right(),
            "title overlaps the left toolbar buttons: title={title:?}, settings={settings:?}"
        );
        assert!(
            title.right() <= minimize.left(),
            "title overlaps the window controls: title={title:?}, minimize={minimize:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn cached_panels_skip_shell_only_updates_and_refresh_on_panel_changes(cx: &mut TestAppContext) {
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
            let files = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| {
                    document.language == Language::Lucid
                        && !document
                            .path
                            .to_string_lossy()
                            .starts_with("alchitry-component:")
                })
                .map(|document| document.id)
                .take(2)
                .collect::<Vec<_>>();
            assert_eq!(files.len(), 2);
            shell.update(cx, |shell, cx| {
                shell.open_file(files[0], window, cx);
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            (files[0], files[1])
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.draw(cx).clear(cx);
        let (project_renders, output_renders, editor_renders) = {
            let shell = shell.read(cx);
            (
                shell.project_panel.read(cx).render_count(),
                shell.output_panel.read(cx).render_count(),
                shell.editor_panels[0].panel.read(cx).render_count(),
            )
        };
        assert!(project_renders > 0);
        assert!(output_renders > 0);
        assert!(editor_renders > 0);

        shell.update(cx, |shell, cx| {
            *shell.shared.status.borrow_mut() = "Status-only update".to_owned();
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert_eq!(
            shell.read(cx).project_panel.read(cx).render_count(),
            project_renders
        );
        assert_eq!(
            shell.read(cx).output_panel.read(cx).render_count(),
            output_renders
        );
        assert_eq!(
            shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .render_count(),
            editor_renders
        );

        shell.update(cx, |shell, cx| {
            *shell.shared.active_file.borrow_mut() = Some(second_file);
            cx.notify();
        });
        window.draw(cx).clear(cx);
        assert!(shell.read(cx).project_panel.read(cx).render_count() > project_renders);
        assert_eq!(
            window
                .find(format!("project-file-{}", second_file.0))
                .label(),
            Some("Active project file")
        );
        assert_eq!(
            window
                .find(format!("project-file-{}", first_file.0))
                .label(),
            Some("Project file")
        );

        let (project_before_notify, output_before_notify, editor_before_notify) = {
            let shell = shell.read(cx);
            (
                shell.project_panel.read(cx).render_count(),
                shell.output_panel.read(cx).render_count(),
                shell.editor_panels[0].panel.read(cx).render_count(),
            )
        };
        shell.update(cx, |shell, cx| {
            shell.project_panel.update(cx, |_, cx| cx.notify());
            shell.output_panel.update(cx, |_, cx| cx.notify());
            shell.editor_panels[0].panel.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
        window.draw(cx).clear(cx);
        let shell = shell.read(cx);
        assert!(shell.project_panel.read(cx).render_count() > project_before_notify);
        assert!(shell.output_panel.read(cx).render_count() > output_before_notify);
        assert!(shell.editor_panels[0].panel.read(cx).render_count() > editor_before_notify);
    })
    .unwrap();
}

#[gpui_kit::test]
fn file_creation_registers_a_first_class_tab_and_preserves_dirty_documents(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/wrapper.luc",
        NewFileKind::Lucid,
        "module unique_module () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (source_file, source_path, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path.clone(), window, cx)
            });
            let documents = shell.read(cx).shared.documents.borrow();
            let source = documents
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .unwrap();
            (source.id, source.path.clone(), source.text.clone())
        })
        .unwrap();
    let dirty_text = format!("{original_text}\n// keep this unsaved edit\n");
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(source_file, window, cx);
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(source_file, dirty_text.clone())
            );
            shell.create_new_file(NewFileKind::Lucid, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let file_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new file dialog should open");
    let parent_size = cx
        .update_window(window_handle.into(), |_, window, _| window.bounds().size)
        .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    cx.update_window(file_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("title-bar").is_some());
        assert!(window.try_find("close-window").is_some());
    })
    .unwrap();
    cx.run_until_parked();
    let fitted_dialog_size = cx
        .update_window(file_dialog, |_, window, _| window.bounds().size)
        .unwrap();
    assert_ne!(fitted_dialog_size, size(px(480.), px(240.)));
    assert!(fitted_dialog_size.width >= px(360.));
    assert!(fitted_dialog_size.height >= px(240.));
    assert!(fitted_dialog_size.height < parent_size.height);
    cx.update_window(file_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-file-name-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.input("created_module", cx);
        window.click("create-project-file", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let (source_after, created_file, source_panel_id, created_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let project_directory = path.parent().unwrap();
            let created_path = project_directory.join("source/created_module.luc");
            assert!(created_path.exists());
            assert!(fs::read_to_string(&source_path).unwrap() == original_text);

            let (source_after, created_file) = {
                let documents = shell.read(cx).shared.documents.borrow();
                let source = documents
                    .iter()
                    .find(|document| document.path == source_path)
                    .unwrap();
                let created = documents
                    .iter()
                    .find(|document| document.path == created_path)
                    .unwrap();
                assert!(source.dirty);
                assert_eq!(source.text, dirty_text);
                assert!(!created.dirty);
                (source.id, created.id)
            };
            let source_panel_id = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == source_after)
                .map(|entry| PanelId::from(entry.panel.entity_id()))
                .unwrap();
            let created_panel_id = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == created_file)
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
                source_panel_id,
            )
            .unwrap();
            assert_eq!(group_panels, vec![source_panel_id, created_panel_id]);
            assert_eq!(
                *shell.read(cx).shared.active_file.borrow(),
                Some(created_file)
            );
            assert!(
                window
                    .find(format!("editor-tab-{}", source_after.0))
                    .visible()
            );
            assert!(
                window
                    .find(format!("editor-tab-{}", created_file.0))
                    .visible()
            );
            window.click(format!("editor-tab-{}", source_after.0), cx);
            (
                source_after,
                created_file,
                source_panel_id,
                created_panel_id,
            )
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(source_after)
        );
        window.click(format!("editor-tab-{}", created_file.0), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(created_file)
        );
        // Dragging the second file tab onto the first rearranges tabs in the dock tab bar.
        window.render_frame(cx);
        let source_bounds = window
            .find(format!("editor-tab-{}", source_after.0))
            .bounds();
        let created_bounds = window
            .find(format!("editor-tab-{}", created_file.0))
            .bounds();
        let from = created_bounds.center();
        let to = source_bounds.center();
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

    cx.update_window(window_handle.into(), |_, window, cx| {
        let group_panels = tab_group_panels(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .unwrap()
                .root(),
            source_panel_id,
        )
        .unwrap();
        assert_eq!(group_panels, vec![created_panel_id, source_panel_id]);

        shell.update(cx, |shell, cx| {
            shell.create_new_file(NewFileKind::Lucid, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let duplicate_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("duplicate file dialog should open");
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-file-name-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.input("wrapper", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        window.click("create-project-file", cx);
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        assert!(window.try_find("title-bar").is_some());
    })
    .unwrap();
    cx.update(|_| {
        assert_eq!(
            fs::read_to_string(path.parent().unwrap().join("source/created_module.luc")).unwrap(),
            "module created_module () {\n}\n"
        );
    });
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.click("cancel-create-file", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn module_testbench_creation_uses_the_module_name_and_generated_template(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/unique_module.luc",
        NewFileKind::Lucid,
        "module unique_module #(WIDTH=8) (input clk, input rst_n, input in, output out) {}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
            shell.create_module_testbench("unique_module", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("module testbench dialog should open");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("create-project-file", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|_| {
        let testbench = path.parent().unwrap().join("tests/test_unique_module.py");
        let contents = fs::read_to_string(testbench).unwrap();
        assert!(contents.contains("@alchitry.target(\"unique_module\", WIDTH=8)"));
        assert!(contents.contains("async def test_unique_module(dut):"));
        assert!(contents.contains("io.in_.value = 0"));
    });
}

#[gpui_kit::test]
fn new_file_dialog_rejects_invalid_lucid_module_names(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    // Register a Lucid file whose module name differs from its file name.
    create_project_file(
        &path,
        "source/wrapper.luc",
        NewFileKind::Lucid,
        "module unique_module () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
            shell.create_new_file(NewFileKind::Lucid, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new file dialog should open");
    let mod_key = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    // Let the dialog fit itself to its content before any error is shown.
    cx.update_window(dialog, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    let fitted_size = cx
        .update_window(dialog, |_, window, _| window.bounds().size)
        .unwrap();
    // The test platform records the fitted size without resizing the viewport, so apply it.
    cx.simulate_window_resize(dialog, fitted_size);
    cx.run_until_parked();
    // Uppercase and underscore-prefixed names are not valid Lucid module names.
    for name in ["Counter", "_counter"] {
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            window.click("new-file-name-input", cx);
            window.press(&format!("{mod_key}-a"), cx);
            window.input(name, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-file-error").is_some());
            window.click("create-project-file", cx);
            window.render_frame(cx);
            assert!(window.try_find("new-file-error").is_some());
            // The dialog is sized up front to fit the error above the buttons.
            assert_eq!(window.bounds().size, fitted_size);
            let error = window.find("new-file-error").bounds();
            let create = window.find("create-project-file").bounds();
            assert!(error.bottom() <= create.top());
        })
        .unwrap();
    }
    // Editing the name clears the error.
    cx.update_window(dialog, |_, window, cx| {
        window.press(&format!("{mod_key}-a"), cx);
        window.input("valid_name", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_none());
    })
    .unwrap();
    // The module name must also be unique across the project's source files.
    cx.update_window(dialog, |_, window, cx| {
        window.press(&format!("{mod_key}-a"), cx);
        window.input("unique_module", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        window.click("create-project-file", cx);
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        window.click("cancel-create-file", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    let source_dir = path.parent().unwrap().join("source");
    assert!(!source_dir.join("Counter.luc").exists());
    assert!(!source_dir.join("_counter.luc").exists());
    assert!(!source_dir.join("unique_module.luc").exists());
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
fn project_creation_validation_and_theme_setting_is_available(cx: &mut TestAppContext) {
    let validation_workspace = TestDirectory::new();
    fs::create_dir(validation_workspace.0.join("Existing Project")).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| {
        gpui_kit::component::Theme::update(cx, |theme| theme.font_size = px(18.));
    });
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("New Project");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let project_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new project dialog should open");
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    let parent_size = cx
        .update_window(window_handle.into(), |_, window, _| window.bounds().size)
        .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("title-bar").is_some());
        assert!(window.try_find("close-window").is_some());
        assert_eq!(window.find("title-bar").bounds().size.height, px(45.));
    })
    .unwrap();
    cx.run_until_parked();
    // The test platform records `Window::resize` without relaying out the window, so replay the
    // requested size the way a real platform's resize event would.
    let requested_size = cx
        .update_window(project_dialog, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(project_dialog, requested_size);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        let fitted_size = window.viewport_size();
        // Platforms truncate fractional window sizes, so the fitted size must be whole pixels.
        assert_eq!(f32::from(fitted_size.width).fract(), 0.);
        assert_eq!(f32::from(fitted_size.height).fract(), 0.);
        assert_ne!(fitted_size, size(px(480.), px(240.)));
        assert!(fitted_size.width >= px(360.));
        assert!(fitted_size.height >= px(240.));
        assert!(fitted_size.height < parent_size.height);

        let board_positions = (0..BOARD_DISPLAY_ORDER.len())
            .map(|index| {
                let bounds = window.find(format!("new-project-board-{index}")).bounds();
                (bounds.top(), bounds.left())
            })
            .collect::<Vec<_>>();
        assert!(board_positions.windows(2).all(|pair| {
            pair[0].0 < pair[1].0 || (pair[0].0 == pair[1].0 && pair[0].1 < pair[1].1)
        }));
        // The fitted dialog is wide enough to show the boards as two rows of four.
        assert!(
            board_positions[..4]
                .iter()
                .all(|position| position.0 == board_positions[0].0)
        );
        assert!(
            board_positions[4..]
                .iter()
                .all(|position| position.0 == board_positions[4].0)
        );
        assert!(board_positions[4].0 > board_positions[0].0);

        let templates = shell.read(cx).templates.clone();
        for (board_index, board) in BOARD_DISPLAY_ORDER.into_iter().enumerate() {
            window.click(format!("new-project-board-{board_index}"), cx);
            window.render_frame(cx);
            for (template_index, template) in templates.iter().enumerate() {
                assert_eq!(
                    window
                        .try_find(format!("new-project-template-{template_index}"))
                        .is_some(),
                    template.compatible_boards.contains(&board),
                    "template filtering did not match {board} for {}",
                    template.id
                );
            }
        }
        // Changing the selected board must not change button widths and reflow the rows.
        let first_row_top = window.find("new-project-board-0").bounds().top();
        for index in 1..4 {
            assert_eq!(
                window
                    .find(format!("new-project-board-{index}"))
                    .bounds()
                    .top(),
                first_row_top
            );
        }

        let create_bounds = window.find("create-project").bounds();
        assert!(create_bounds.bottom() <= px(0.) + fitted_size.height);
        assert!(create_bounds.right() <= px(0.) + fitted_size.width);
        // The whole form must fit above the footer without scrolling: the last form row plus
        // the form's bottom padding has to end before the footer's top padding and border.
        let destination_bounds = window.find("choose-destination").bounds();
        let cancel_bounds = window.find("cancel-create").bounds();
        assert!(destination_bounds.bottom() + px(24.) <= cancel_bounds.top() - px(12.));
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.click("new-project-workspace-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        let workspace_text = validation_workspace.0.display().to_string();
        window.input(&workspace_text, cx);
        window.click("new-project-name-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        window.press("backspace", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Enter a project name.").is_some());
        assert_eq!(window.find("create-project").disabled(), Some(true));
        window.click("create-project", cx);
        window.render_frame(cx);
        assert!(window.try_find("new-project-name-error").is_some());
        assert!(window.try_find("new-project-error").is_none());
    })
    .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.click("new-project-name-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        window.input("Existing Project", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find_by_label(
                    "A folder named 'Existing Project' already exists in this workspace."
                )
                .is_some()
        );
    })
    .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.click("new-project-name-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        window.input("Sample Project", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-project-name-error").is_none());
        assert_ne!(window.find("create-project").disabled(), Some(true));
        window.click("new-project-workspace-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.press("backspace", cx);
        window.click("create-project", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find_by_label("Choose a workspace folder first.")
                .is_some()
        );
    })
    .unwrap();
    let fitted_template_height = cx
        .update_window(project_dialog, |_, window, cx| {
            window.render_frame(cx);
            let height = window
                .find("new-project-template-region")
                .bounds()
                .size
                .height;
            assert!(height >= px(140.));
            height
        })
        .unwrap();
    let taller_size = size(requested_size.width, requested_size.height + px(200.));
    cx.simulate_window_resize(project_dialog, taller_size);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        // The template list absorbs the extra height so the dialog has no empty gap.
        let template_height = window
            .find("new-project-template-region")
            .bounds()
            .size
            .height;
        assert!(
            template_height >= fitted_template_height + px(190.),
            "template list grew from {fitted_template_height:?} to only {template_height:?}"
        );
        let create_bounds = window.find("create-project").bounds();
        assert!(create_bounds.bottom() <= px(0.) + window.viewport_size().height);
    })
    .unwrap();
    // At the minimum window width the board buttons wrap instead of being clipped.
    let narrow_size = size(px(360.), taller_size.height);
    cx.simulate_window_resize(project_dialog, narrow_size);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        let viewport_width = px(0.) + window.viewport_size().width;
        for index in 0..BOARD_DISPLAY_ORDER.len() {
            let bounds = window.find(format!("new-project-board-{index}")).bounds();
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= viewport_width,
                "board {index} at {bounds:?} is clipped by a {viewport_width:?} wide window"
            );
        }
        for id in ["choose-destination", "cancel-create", "create-project"] {
            assert!(window.find(id).bounds().right() <= viewport_width);
        }
        window.click("cancel-create", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("application-menu", cx);
        assert!(window.try_find_by_label("Light Theme").is_none());
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let settings_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-theme", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-theme-dark").is_some());
        assert!(window.try_find("settings-theme-light").is_some());
        window.click("settings-theme-light", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.theme().background, gpui_kit::rgb(0xffffff).into());
        assert_eq!(
            shell.read(cx).settings_store.settings().theme,
            ThemeMode::Light
        );
    });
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
fn toolchain_settings_configure_validate_persist_and_drive_build(cx: &mut TestAppContext) {
    use crate::settings::SettingsStore;

    let directory = TestDirectory::new();
    let vivado_dir = directory.0.join("Vivado");
    let vivado_exe = vivado_dir.join("bin").join(if cfg!(windows) {
        "vivado.bat"
    } else {
        "vivado"
    });
    fs::create_dir_all(vivado_exe.parent().unwrap()).unwrap();
    fs::write(&vivado_exe, "").unwrap();

    let icecube_dir = directory.0.join("iCEcube2");
    let synpwrap = if cfg!(windows) {
        icecube_dir.join("sbt_backend/bin/win32/opt/synpwrap/synpwrap.exe")
    } else {
        icecube_dir.join("sbt_backend/bin/linux/opt/synpwrap/synpwrap")
    };
    fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
    fs::write(&synpwrap, "").unwrap();
    fs::create_dir_all(icecube_dir.join("synpbase")).unwrap();

    let license = directory.0.join("license.dat");
    fs::write(&license, "FEATURE").unwrap();

    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();

    cx.run_until_parked();
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    assert_ne!(dialog_window.window_id(), main_window.window_id());
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    let main_bounds = cx
        .update_window(main_window.into(), |_, window, _| window.bounds())
        .unwrap();
    let dialog_bounds = cx
        .update_window(dialog_window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("settings-form").is_some());
            window.bounds()
        })
        .unwrap();
    assert_eq!(dialog_bounds.center(), main_bounds.center());

    // Category selection swaps the right-hand settings section.
    cx.update_window(dialog_window, |_, window, cx| {
        window.click("settings-section-line-wrap", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-editor-line-wrap").is_some());
        window.click("settings-editor-line-wrap", cx);
        window.click("settings-section-vivado", cx);
        window.render_frame(cx);

        // Invalid paths show a validation error and leave the dialog open.
        window.click("settings-vivado-input", cx);
        window.input(
            directory
                .0
                .join("missing-vivado")
                .to_string_lossy()
                .as_ref(),
            cx,
        );
        window.render_frame(cx);
        window.click("save-settings", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-form").is_some());

        // Correct the Vivado path and configure iCEcube2 and its license.
        window.click("settings-vivado-clear", cx);
        window.click("settings-vivado-input", cx);
        window.input(vivado_dir.to_string_lossy().as_ref(), cx);
        window.click("settings-section-icecube", cx);
        window.click("settings-icecube-input", cx);
        window.input(icecube_dir.to_string_lossy().as_ref(), cx);
        window.click("settings-icecube-license-input", cx);
        window.input(license.to_string_lossy().as_ref(), cx);
        window.click("settings-section-open-source", cx);
        window.render_frame(cx);
        window.click("settings-cu-open-source-build", cx);
        window.click("settings-au-pt-open-source-build", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
    assert!(
        cx.update(|cx| dialog_window.update(cx, |_, _, _| ()))
            .is_err()
    );
    let reloaded = SettingsStore::load_from(settings_file.clone());
    let config = reloaded.settings().to_build_config();
    assert_eq!(config.vivado_path.as_deref(), Some(vivado_dir.as_path()));
    assert_eq!(config.icecube_path.as_deref(), Some(icecube_dir.as_path()));
    assert_eq!(config.icecube_license.as_deref(), Some(license.as_path()));
    assert_eq!(
        config.ice40_backend,
        alchitry_build::Ice40Backend::OpenSource
    );
    assert_eq!(
        config.artix7_backend,
        alchitry_build::Artix7Backend::OpenSource
    );
    assert!(reloaded.settings().editor_line_wrap);

    // Reopening repopulates saved fields; Clear remains local until Save.
    cx.update_window(main_window.into(), |_, window, cx| {
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let reopened_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should reopen");
    cx.update_window(reopened_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-vivado-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.press(&format!("{mod_key}-c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(vivado_dir.to_string_lossy().into_owned())
        );
        window.click("settings-vivado-clear", cx);
        window.click("cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
    assert_eq!(
        cx.update(|cx| { shell.read(cx).settings_store.settings().vivado_path.clone() }),
        Some(vivado_dir.clone())
    );
}

#[gpui_kit::test]
fn output_panel_supports_scrolling_selection_copy_and_search(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    let mod_key = |key: &str| -> String {
        if cfg!(target_os = "macos") {
            format!("cmd-{key}")
        } else {
            format!("ctrl-{key}")
        }
    };

    let output_editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                *shell.shared.status.borrow_mut() = "Build complete".to_owned();
                let mut lines = Vec::new();
                for index in 0..80 {
                    if index == 5 || index == 60 {
                        lines.push(format!("line {index:02}: needle match"));
                    } else {
                        lines.push(format!("line {index:02}: normal output message"));
                    }
                }
                *shell.shared.job_output.borrow_mut() = lines;
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);
            shell.read(cx).output_panel.read(cx).editor.clone()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let output_snapshot = window.find_by_label("Build Log");
        assert!(output_snapshot.visible());

        // Focus output and verify read-only rejects typed edits.
        let focus_handle = output_editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        let before = output_editor.read(cx).value().to_string();
        // The build log shows only job output, not the status line.
        assert!(before.starts_with("line 00:"));
        assert!(!before.contains("Build complete"));
        window.input("should-not-edit", cx);
        window.render_frame(cx);
        assert_eq!(output_editor.read(cx).value().as_ref(), before);

        // Populating job output while at the bottom tails to the end; reset to top to test scrolling down.
        assert!(output_editor.read(cx).scroll_y_f64() < -100.0);
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.set_scroll_y_f64(0.0, cx);
        });
        window.render_frame(cx);

        // Scrolling via mouse wheel moves viewport down and back up.
        assert_eq!(output_editor.read(cx).scroll_y_f64(), 0.0);
        window.scroll(
            "output-region",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-300.))),
            cx,
        );
        window.render_frame(cx);
        let scrolled_y = output_editor.read(cx).scroll_y_f64();
        assert!(
            scrolled_y < -10.0,
            "expected output to scroll vertically, got {scrolled_y}"
        );

        // Selection and copy write selected text to the clipboard.
        let needle_start = before.find("line 05: needle match").unwrap();
        let needle_end = needle_start + "line 05: needle match".len();
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(needle_start..needle_end, cx);
        });
        window.render_frame(cx);
        window.press(&mod_key("c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("line 05: needle match".to_owned())
        );

        // Status or job output updates preserve non-empty selection and scrolled-up viewport.
        output_editor.update(cx, |state, cx| {
            state.set_scroll_y_f64(-200.0, cx);
        });
        window.render_frame(cx);
        let pinned_scroll = output_editor.read(cx).scroll_y_f64();
        shell.update(cx, |shell, cx| {
            *shell.shared.status.borrow_mut() = "Analyzing top.luc".to_owned();
            shell
                .shared
                .job_output
                .borrow_mut()
                .push("line 80: appended".to_owned());
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(
            output_editor.read(cx).selected_value().as_ref(),
            "line 05: needle match"
        );
        assert!((output_editor.read(cx).scroll_y_f64() - pinned_scroll).abs() < 2.0);

        // Search opens in find-only mode, highlights matches, advances, and closes on Escape.
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.set_scroll_y_f64(0.0, cx);
        });
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        window.press(&mod_key("f"), cx);
        assert!(output_editor.read(cx).search_session().open);
        assert!(!output_editor.read(cx).search_session().replace_mode);

        // Replace shortcut must not enable replace mode on read-only output.
        let replace_shortcut = if cfg!(target_os = "macos") {
            "cmd-shift-f"
        } else {
            "ctrl-h"
        };
        window.press(replace_shortcut, cx);
        assert!(!output_editor.read(cx).search_session().replace_mode);

        window.input("needle", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let session = output_editor.read(cx).search_session().clone();
        assert_eq!(session.query, "needle");
        assert_eq!(session.matcher.len(), 2);
        assert_eq!(session.matcher.current_match_index(), 0);

        // Pressing Enter jumps to the second match on line 60 and scrolls down to it.
        window.press("enter", cx);
        assert_eq!(
            output_editor
                .read(cx)
                .search_session()
                .matcher
                .current_match_index(),
            1
        );
        assert!(output_editor.read(cx).scroll_y_f64() < -100.0);

        window.press("escape", cx);
        assert!(!output_editor.read(cx).search_session().open);

        // Select All + Copy copies the full output text.
        window.press(&mod_key("a"), cx);
        window.press(&mod_key("c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(output_editor.read(cx).value().to_string())
        );

        // When scrolled to the bottom without a selection, appended job output tails the bottom.
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.set_scroll_y_f64(-10_000.0, cx);
        });
        window.render_frame(cx);
        let bottom_before = output_editor.read(cx).scroll_y_f64();
        shell.update(cx, |shell, cx| {
            let mut output = shell.shared.job_output.borrow_mut();
            for extra in 81..90 {
                output.push(format!("line {extra:02}: trailing line"));
            }
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        let bottom_after = output_editor.read(cx).scroll_y_f64();
        assert!(
            bottom_after < bottom_before,
            "expected appended output to tail bottom ({bottom_after} < {bottom_before})"
        );
    })
    .unwrap();
}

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
fn output_panel_fits_above_status_bar_and_tails_when_job_finishes(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let output_editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                *shell.shared.status.borrow_mut() = "Building project".to_owned();
                *shell.shared.job_output.borrow_mut() = Vec::new();
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);

            for chunk in 0..4 {
                shell.update(cx, |shell, cx| {
                    let mut out = shell.shared.job_output.borrow_mut();
                    for i in 0..20 {
                        out.push(format!("INFO: chunk {chunk} line {i:02} Vivado build step"));
                    }
                    shell.output_panel.update(cx, |_, cx| cx.notify());
                });
                window.render_frame(cx);
            }
            shell.update(cx, |shell, cx| {
                *shell.shared.status.borrow_mut() = "Build succeeded in 12.3s".to_owned();
                shell
                    .shared
                    .job_output
                    .borrow_mut()
                    .push("FINAL_BUILD_FINISHED_LINE".to_owned());
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            window.render_frame(cx);
            shell.read(cx).output_panel.read(cx).editor.clone()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let viewport = window.viewport_size();
        let status_bounds = window.find("workspace-status-bar").bounds();
        let output_region = window.find("output-region").bounds();
        let output_dock_bounds = shell.read(cx).output_dock_area.read(cx).bounds();
        assert!(
            (status_bounds.size.height - px(18. * 2.5)).abs() <= px(0.5),
            "expected a 2.5rem status bar, got {status_bounds:?}"
        );
        assert!(
            (status_bounds.bottom() - viewport.height).abs() <= px(0.5),
            "expected status bar flush with window bottom: status={status_bounds:?}, viewport={viewport:?}"
        );
        assert!(
            output_dock_bounds.bottom() <= status_bounds.top() + px(0.5),
            "output dock overlapped status bar: output={output_dock_bounds:?}, status={status_bounds:?}"
        );
        assert!(
            output_region.bottom() <= status_bounds.top() + px(0.5),
            "output region overlapped status bar: output={output_region:?}, status={status_bounds:?}"
        );

        let state = output_editor.read(cx);
        let input_bounds = state.input_bounds();
        let content_h = state.content_height_f64();
        let min_scroll_y = -(content_h - f64::from(f32::from(input_bounds.size.height))).max(0.0);
        assert!(
            (state.scroll_y_f64() - min_scroll_y).abs() <= 1.0,
            "expected output to tail to bottom ({min_scroll_y}), got {}",
            state.scroll_y_f64()
        );
        let text = state.value().to_string();
        let marker_start = text.find("FINAL_BUILD_FINISHED_LINE").unwrap();
        let last_line_bounds = state
            .range_to_bounds(&(marker_start..text.len()))
            .expect("expected final build line to have laid-out bounds");
        assert!(
            last_line_bounds.top() >= input_bounds.top() - px(0.5)
                && last_line_bounds.bottom() <= input_bounds.bottom() + px(0.5),
            "expected final build line inside input viewport: last={last_line_bounds:?}, input={input_bounds:?}"
        );
        assert!(
            last_line_bounds.bottom() <= status_bounds.top() + px(0.5),
            "expected final build line above status bar: last={last_line_bounds:?}, status={status_bounds:?}"
        );
    })
    .unwrap();

    // Resizing to a shorter window keeps the output dock above the status bar and inside the viewport.
    cx.simulate_window_resize(window_handle.into(), size(px(800.), px(400.)));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.viewport_size();
        let status_bounds = window.find("workspace-status-bar").bounds();
        let output_dock_bounds = shell.read(cx).output_dock_area.read(cx).bounds();
        let output_region = window.find("output-region").bounds();
        assert!(
            (status_bounds.size.height - px(18. * 2.5)).abs() <= px(0.5),
            "expected a 2.5rem status bar after resize, got {status_bounds:?}"
        );
        assert!(
            (status_bounds.bottom() - viewport.height).abs() <= px(0.5),
            "expected status bar at bottom after resize: status={status_bounds:?}, viewport={viewport:?}"
        );
        assert!(
            output_dock_bounds.bottom() <= status_bounds.top() + px(0.5),
            "output dock extended past status bar after resize: output={output_dock_bounds:?}, status={status_bounds:?}"
        );
        assert!(
            output_region.bottom() <= viewport.height + px(0.5),
            "output region clipped by window bottom after resize: output={output_region:?}, viewport={viewport:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_tree_folders_collapse_rename_and_delete_preserve_dirty_buffers(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let extra_luc = create_project_file(
        &project_path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (top_id, helper_id, expanded_height) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);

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
            // The Components section starts collapsed, hiding its component files.
            assert!(
                shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:Sources/Components")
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

            let (top_id, helper_id) = shell.read(cx).shared.documents.borrow().iter().fold(
                (None, None),
                |(top, helper), doc| {
                    if doc.path.ends_with("alchitry_top.luc") {
                        (Some(doc.id), helper)
                    } else if doc.path == extra_luc {
                        (top, Some(doc.id))
                    } else {
                        (top, helper)
                    }
                },
            );
            let (top_id, helper_id) = (top_id.unwrap(), helper_id.unwrap());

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
            (top_id, helper_id, expanded_height)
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
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window_handle.into(), |_, window, cx| {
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

    // Dirty both top and helper, then rename helper while preserving dirty edits.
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
        assert!(extra_luc.exists());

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
        assert!(renamed_path.is_file() && !extra_luc.exists());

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

    // Deleting the renamed file removes it from disk and .alp while keeping dirty top edits.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let renamed_path = directory.0.join("project/source/helper_renamed.luc");
        shell.update(cx, |shell, cx| {
            shell.delete_project_file_path(project_path, renamed_path.clone(), window, cx);
        });
        window.render_frame(cx);
        assert!(!renamed_path.exists());
        let docs = shell.read(cx).shared.documents.borrow();
        assert!(docs.iter().all(|d| d.path != renamed_path));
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
fn last_project_setting_persists_and_clears_invalid_path(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let settings_dir = TestDirectory::new();
    let settings_file = settings_dir.0.join("gui_settings.json");

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = crate::settings::SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        let reloaded = crate::settings::SettingsStore::load_from(settings_file.clone());
        assert_eq!(
            reloaded.settings().last_project.as_ref(),
            Some(&project_path)
        );

        // Missing last project is cleared cleanly without panicking.
        let missing = settings_dir.0.join("missing/missing.alp");
        shell.update(cx, |shell, cx| {
            shell.settings_store.set_last_project(Some(missing.clone()));
            shell.open_project_path(missing, window, cx);
        });
        assert_eq!(shell.read(cx).settings_store.settings().last_project, None);
    })
    .unwrap();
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
fn ip_core_stubs_appear_under_ip_cores_and_editor_has_gutter_margin(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let project_dir = directory.0.join("ip_project");
    fs::create_dir_all(project_dir.join("source")).unwrap();
    fs::create_dir_all(project_dir.join("constraint")).unwrap();
    fs::create_dir_all(project_dir.join("ip")).unwrap();
    fs::write(
        project_dir.join("source/alchitry_top.luc"),
        "module alchitry_top (input clk, output led) {\n    clk_wiz_0 wiz (.clk_in1(clk), .clk_out1(led))\n}\n",
    )
    .unwrap();
    fs::write(project_dir.join("constraint/pins.acf"), "pin clk C11;\n").unwrap();
    fs::write(
        project_dir.join("ip/clk_wiz_0.luc"),
        "module clk_wiz_0 (input clk_in1, output clk_out1) {\n    always {\n        clk_out1 = clk_in1\n    }\n}\n",
    )
    .unwrap();
    fs::write(project_dir.join("ip/clk_wiz_0.xci"), "<ipxact:component/>").unwrap();
    let alp_path = project_dir.join("ip_project.alp");
    fs::write(
        &alp_path,
        r#"{
  "project": {
    "type": "V1.3",
    "projectName": "IP Tree Project",
    "board": "Alchitry Au",
    "sourceFiles": [
      { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
    ],
    "constraintFiles": [
      { "file": { "type": "DiskFile", "path": "constraint/pins.acf" } }
    ],
    "ipCores": [
      {
        "name": "clk_wiz_0",
        "stub": { "type": "DiskFile", "path": "ip/clk_wiz_0.luc" },
        "files": [ { "path": "ip/clk_wiz_0.xci" } ]
      }
    ]
  }
}"#,
    )
    .unwrap();

    let session_check = ProjectSession::open(&alp_path).unwrap();
    assert!(
        session_check
            .file_groups()
            .into_iter()
            .find(|group| group.name == "Sources")
            .is_some_and(|sources| {
                sources
                    .files
                    .iter()
                    .all(|file| !file.path.ends_with("clk_wiz_0.luc"))
            }),
        "IP core stub must not appear in Sources group"
    );

    let (window_handle, shell) = workspace(cx);
    let stub_id = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path, window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);

            let stub_id = shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .ip_cores[0]
                .stub
                .expect("ip core stub id");

            let stub_el_id = format!("project-file-{}", stub_id.0);
            // IP cores start collapsed, so their stub files are hidden initially.
            assert!(
                window.try_find(stub_el_id.clone()).is_none(),
                "stub file should be hidden while the IP core entry is collapsed"
            );
            assert!(
                shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("ip:0:clk_wiz_0"),
                "the IP-core branch should start collapsed"
            );
            assert!(
                !shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:IpCores"),
                "the IP-core group should start expanded"
            );
            assert!(
                window.try_find("project-ip-core-ip:0:clk_wiz_0").is_some(),
                "the IP-core branch should be visible"
            );

            // Expanding mounts its stub immediately while the measured reveal animates.
            window.click_with_options(
                "project-ip-core-ip:0:clk_wiz_0",
                gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(10.), px(15.))),
                cx,
            );
            window.render_frame(cx);
            assert!(
                !shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("ip:0:clk_wiz_0"),
                "the IP-core row click should expand its tree state"
            );
            assert!(
                window.try_find(stub_el_id).is_some(),
                "stub row should mount when its IP core expands"
            );
            stub_id
        })
        .unwrap();

    let stub_el_id = format!("project-file-{}", stub_id.0);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let constraints_top = window
            .find("project-folder-group:Constraints")
            .bounds()
            .top();
        let ip_group_top = window.find("project-folder-group:IpCores").bounds().top();
        let ip_entry_top = window.find("project-ip-core-ip:0:clk_wiz_0").bounds().top();
        let stub_top = window.find(stub_el_id.clone()).bounds().top();
        assert!(
            ip_group_top > constraints_top && ip_entry_top > ip_group_top && stub_top > ip_entry_top,
            "expected stub row under IP Cores entry: constraints={constraints_top:?}, ip_group={ip_group_top:?}, ip_entry={ip_entry_top:?}, stub={stub_top:?}"
        );
        window.click_with_options(
            "project-ip-core-ip:0:clk_wiz_0",
            gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(10.), px(15.))),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window.try_find(stub_el_id.clone()).is_some(),
            "stub should remain mounted during collapse"
        );
        let panel = shell.read(cx).project_panel.read(cx);
        let branch_collapsed = panel.is_folder_collapsed("ip:0:clk_wiz_0");
        let group_collapsed = panel.is_folder_collapsed("group:IpCores");
        let branch_bounds = window.find("project-ip-core-ip:0:clk_wiz_0").bounds();
        let group_bounds = window.find("project-folder-group:IpCores").bounds();
        let reveal_bounds = window.find("tree-reveal-group:IpCores").bounds();
        let content_bounds = window.find("tree-content-group:IpCores").bounds();
        let project_bounds = window.find("project-region").bounds();
        assert!(
            branch_collapsed && !group_collapsed,
            "expected only the IP-core branch to collapse: branch={branch_collapsed}, group={group_collapsed}, branch_bounds={branch_bounds:?}, group_bounds={group_bounds:?}, reveal_bounds={reveal_bounds:?}, content_bounds={content_bounds:?}, project_bounds={project_bounds:?}"
        );
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(window.try_find(stub_el_id.clone()).is_none());
        assert!(
            !shell
                .read(cx)
                .project_panel
                .read(cx)
                .is_folder_collapsed("group:IpCores"),
            "the IP-core group should remain expanded after its child settles"
        );
        window.click_with_options(
            "project-ip-core-ip:0:clk_wiz_0",
            gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(10.), px(15.))),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    let editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            window.click_with_options(
                stub_el_id,
                gpui_kit::test::ClickOptions::new().with_offset(gpui_kit::point(px(30.), px(15.))),
                cx,
            );
            let active = *shell.read(cx).shared.active_file.borrow();
            assert_eq!(active, Some(stub_id));
            shell.read(cx).editor_panels[0]
                .panel
                .read(cx)
                .editor
                .clone()
        })
        .unwrap();

    // Verify code editor gutter gap adds extra left margin compared to default GutterStyle (6px).
    let actual_offset = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let state = editor.read(cx);
            let char_bounds = state.range_to_bounds(&(0..1)).unwrap();
            char_bounds.left() - state.input_bounds().left()
        })
        .unwrap();

    struct DefaultGutterProbe(Entity<gpui_kit::component::input::EditorState>);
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
                .child(gpui_kit::component::input::Editor::new(&self.0).size_full())
        }
    }

    let mut default_state = None;
    let probe_window = cx.open_window(size(px(800.), px(600.)), |window, cx| {
        let state = cx.new(|cx| {
            let mut state = gpui_kit::component::input::EditorState::new(window, cx)
                .line_number(true)
                .folding(true)
                .indent_guides(false)
                .default_value("module x() {}\n");
            state.create_gutter_decorations_collection(Vec::new(), cx);
            state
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
        "expected ~5px extra gutter margin (11px vs 6px default), got delta={delta:?} (actual={actual_offset:?}, default={default_offset:?}, stub={stub_id:?})"
    );
}

#[gpui_kit::test]
fn theme_unifies_panel_backgrounds_sashes_and_accent_drop_colors(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path, window, cx);
        });
        window.render_frame(cx);

        let theme = cx.theme();
        let expected_dark_bg: gpui_kit::Hsla = gpui_kit::rgb(0x282828).into();
        let expected_dark_sash: gpui_kit::Hsla = gpui_kit::rgb(0x424242).into();
        let expected_dark_title_bar: gpui_kit::Hsla = gpui_kit::rgb(0x232323).into();
        let expected_dark_accent: gpui_kit::Hsla = gpui_kit::rgb(0xb98416).into();
        assert_eq!(theme.background, expected_dark_bg);
        assert_eq!(theme.font_family, "Ubuntu");
        assert_eq!(theme.font_size, px(18.));
        assert_eq!(theme.mono_font_family, "Ubuntu Mono");
        assert_eq!(theme.mono_font_size, px(20.));
        assert_eq!(theme.colors.list, expected_dark_bg);
        assert_eq!(theme.title_bar, expected_dark_title_bar);
        assert_ne!(theme.title_bar, theme.background);
        assert_eq!(theme.status_bar, expected_dark_title_bar);
        assert_eq!(theme.tab_bar, expected_dark_bg);
        assert_eq!(theme.tab, expected_dark_bg);
        assert_eq!(theme.tab_active, expected_dark_bg);
        assert_eq!(
            theme.highlight_theme.style.editor_background,
            Some(expected_dark_bg)
        );
        assert_eq!(theme.border, expected_dark_sash);
        assert_eq!(theme.colors.input, expected_dark_sash);
        assert_eq!(theme.colors.list_active_border, expected_dark_sash);
        assert_eq!(theme.colors.table_active_border, expected_dark_sash);
        assert_eq!(theme.colors.table_row_border, expected_dark_sash);
        assert_eq!(theme.title_bar_border, expected_dark_sash);
        assert_eq!(theme.status_bar_border, expected_dark_sash);
        assert_eq!(theme.window_border.a, 0.);
        assert_eq!(
            gpui_kit::base::Theme::global(cx).resizable.handle,
            Some(expected_dark_sash)
        );
        assert_eq!(theme.drag_border, expected_dark_accent);
        assert_eq!(theme.drop_target, expected_dark_accent.alpha(0.25));

        // Verify angle-bracket fill highlight in dark mode.
        let panel = shell.read(cx).editor_panels[0].panel.clone();
        let editor = panel.read(cx).editor.clone();
        editor.update(cx, |state, cx| {
            state.set_value(
                "module top () {\n    struct s { a }\n    sig x<s>\n}\n",
                window,
                cx,
            );
            state.set_cursor_position(gpui_kit::component::input::Position::new(2, 9), window, cx);
        });
        window.render_frame(cx);
        panel.update(cx, |panel, cx| {
            panel.update_bracket_highlights(cx);
        });

        // Switch to light theme and confirm unified white panels, 0xcccccc sash, and accent drop target.
        crate::language::theme::LabsTheme::light().apply(cx);
        window.render_frame(cx);

        let theme = cx.theme();
        let expected_light_bg: gpui_kit::Hsla = gpui_kit::rgb(0xffffff).into();
        let expected_light_sash: gpui_kit::Hsla = gpui_kit::rgb(0xcccccc).into();
        let expected_light_title_bar: gpui_kit::Hsla = gpui_kit::rgb(0xf0f0f0).into();
        let expected_light_accent: gpui_kit::Hsla = gpui_kit::rgb(0xfaac1f).into();
        assert_eq!(theme.background, expected_light_bg);
        assert_eq!(theme.font_family, "Ubuntu");
        assert_eq!(theme.font_size, px(18.));
        assert_eq!(theme.mono_font_family, "Ubuntu Mono");
        assert_eq!(theme.mono_font_size, px(20.));
        assert_eq!(theme.colors.list, expected_light_bg);
        assert_eq!(theme.title_bar, expected_light_title_bar);
        assert_ne!(theme.title_bar, theme.background);
        assert_eq!(theme.status_bar, expected_light_title_bar);
        assert_eq!(theme.tab_bar, expected_light_bg);
        assert_eq!(theme.tab, expected_light_bg);
        assert_eq!(theme.tab_active, expected_light_bg);
        assert_eq!(
            theme.highlight_theme.style.editor_background,
            Some(expected_light_bg)
        );
        assert_eq!(theme.border, expected_light_sash);
        assert_eq!(theme.colors.input, expected_light_sash);
        assert_eq!(theme.colors.list_active_border, expected_light_sash);
        assert_eq!(theme.colors.table_active_border, expected_light_sash);
        assert_eq!(theme.colors.table_row_border, expected_light_sash);
        assert_eq!(theme.title_bar_border, expected_light_sash);
        assert_eq!(theme.status_bar_border, expected_light_sash);
        assert_eq!(theme.window_border.a, 0.);
        assert_eq!(
            gpui_kit::base::Theme::global(cx).resizable.handle,
            Some(expected_light_sash)
        );
        assert_eq!(theme.drag_border, expected_light_accent);
        assert_eq!(theme.drop_target, expected_light_accent.alpha(0.28));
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

#[gpui_kit::test]
fn summary_lists_live_problems_and_build_log_shows_only_last_job(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let top_text = "module alchitry_top (input clk, output led[8]) {\n    sig err_sig[4]\n    sig warn_sig[4]\n    always {\n        led = 8b0\n        err_sig = 4b0\n        warn_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";
    fs::write(&top_path, top_text).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(1200.)));
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.job_output.borrow_mut() = vec!["old build line".to_owned()];
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
        window.render_frame(cx);

        // The lower tab is renamed and contains only job output.
        assert!(window.find_by_label("Build Log").visible());
        let log = shell.read(cx).output_panel.read(cx).editor.clone();
        assert_eq!(log.read(cx).value().as_ref(), "old build line");

        // A new build clears the previous log before streaming its own lines.
        shell.update(cx, |shell, cx| {
            shell.shared.job_output.borrow_mut().clear();
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(log.read(cx).value().as_ref(), "");
        shell.update(cx, |shell, cx| {
            shell
                .shared
                .job_output
                .borrow_mut()
                .push("ERROR: new build failed".to_owned());
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(log.read(cx).value().as_ref(), "ERROR: new build failed");

        // The project summary lists live analysis problems, errors first.
        let summary = shell.read(cx).summary_panel.clone();
        let problems = summary.read(cx).problems();
        assert!(
            problems
                .iter()
                .any(|problem| problem.severity == alchitry_diagnostics::Severity::Error),
            "expected an error problem: {problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.severity == alchitry_diagnostics::Severity::Warning),
            "expected a warning problem: {problems:?}"
        );
        assert_eq!(problems[0].severity, alchitry_diagnostics::Severity::Error);
        assert!(
            problems[0].location.starts_with("source/alchitry_top.luc:"),
            "expected project-relative location, got {}",
            problems[0].location
        );
        for problem in &problems {
            assert!(
                !log.read(cx).value().contains(&problem.message),
                "analysis problems must not appear in the build log"
            );
        }

        let summary_id = PanelId::from(summary.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);
        let count = window.find("summary-problem-count");
        assert!(count.visible());
        assert!(
            count
                .label()
                .is_some_and(|label| label.starts_with("Problems: ")),
            "unexpected problem count label: {:?}",
            count.label()
        );
        assert!(
            window
                .find("summary-build-status")
                .label()
                .is_some_and(|label| label.contains("Not built")),
            "expected the initial build status to be not built"
        );

        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(TimingSummary {
                    constraints_met: true,
                    wns_ns: Some(0.125),
                    tns_ns: Some(0.0),
                    ..Default::default()
                }),
                utilization: Some(UtilizationSummary {
                    resources: vec![
                        ResourceUsage {
                            name: "LUT".to_owned(),
                            used: 26.0,
                            available: Some(20_800.0),
                        },
                        ResourceUsage {
                            name: "IO".to_owned(),
                            used: 164.0,
                            available: Some(170.0),
                        },
                    ],
                }),
            });
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert!(
            window
                .find("summary-build-status")
                .label()
                .is_some_and(|label| label.contains("Succeeded")),
            "expected a successful build status"
        );
        assert!(
            window
                .find("summary-timing")
                .label()
                .is_some_and(|label| label.contains("Timing met") && label.contains("WNS")),
            "expected the timing report details"
        );
        assert!(
            window
                .find("summary-utilization-0")
                .label()
                .is_some_and(|label| label.contains("LUT 26 / 20800 (0.1%)")),
            "expected the LUT utilization details"
        );
        assert!(
            window
                .find("summary-utilization-1")
                .label()
                .is_some_and(|label| label.contains("IO 164 / 170 (96.5%)")),
            "expected the IO utilization details"
        );
        let utilization_card = window.find("summary-utilization-1").bounds();
        let bar = window.find("summary-utilization-bar-1").bounds();
        let fill = window.find("summary-utilization-fill-1").bounds();
        assert!(
            bar.size.width > px(100.),
            "utilization track should expand to the full content width: {bar:?}"
        );
        assert!(
            ((bar.left() - utilization_card.left()) - (utilization_card.right() - bar.right()))
                .abs()
                <= px(0.5),
            "utilization track should span the card's padded content width: {bar:?} vs {utilization_card:?}"
        );
        let fill_fraction = fill.size.width / bar.size.width;
        assert!(
            (fill_fraction - 164.0 / 170.0).abs() <= 0.01,
            "utilization fill should match 164/170 (96.5%), got {fill_fraction:.3}"
        );

        // Clicking a problem opens its file with the caret at the problem.
        let problem_index = 0usize;
        let problem_row = window.find(("summary-problem", problem_index));
        assert!(
            problem_row.visible(),
            "first problem row is outside the viewport: {:?}",
            problem_row.bounds()
        );
        window.click(("summary-problem", problem_index), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let summary = shell.read(cx).summary_panel.clone();
        let first = summary.read(cx).problems()[0].clone();
        let panel = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == first.file)
            .map(|entry| entry.panel.clone())
            .expect("problem file should be open");
        let cursor = panel.read(cx).editor.read(cx).cursor();
        assert_eq!(cursor, first.offset);
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_loads_previous_build_reports(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let mut session = ProjectSession::open(&project_path).unwrap();
    drop(session.analysis.take_events());
    let board = session.info.board.unwrap();
    let build_directory = project_path.parent().unwrap().join("build");
    fs::create_dir_all(&build_directory).unwrap();
    fs::write(
        build_directory.join("timing_summary_routed.rpt"),
        if board.family() == alchitry_boards::FpgaFamily::Artix7 {
            "WNS(ns): 0.125 TNS(ns): 0.000"
        } else {
            "Worst Slack : 0.125\nTotal Negative Slack : 0.000"
        },
    )
    .unwrap();
    if board.family() == alchitry_boards::FpgaFamily::Artix7 {
        fs::write(
            build_directory.join("utilization_routed.rpt"),
            "+----------------------+--------+-----------+--------+\n| Site Type            | Used   | Available | Util%  |\n+----------------------+--------+-----------+--------+\n| Slice LUTs*          | 26     | 20800     | 0.12   |\n",
        )
        .unwrap();
    } else {
        fs::write(
            build_directory.join("placer.log"),
            "Final Design Statistics\nNumber of LUTs: 26\nNumber of DFFs: 18\nLogicCells: 20800\nDevice Utilization Summary\nLogicCells: 26/20800 (0%)\nPLBs: 2/100\nBRAMs: 0/2\nIOs and GBIOs: 9/20\n",
        )
        .unwrap();
    }

    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.set_session(session, window, cx);
        });
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);

        assert!(
            window
                .find("summary-build-status")
                .label()
                .is_some_and(|label| label.contains("Previous build")),
            "expected the previous build status"
        );
        assert!(
            window
                .find("summary-timing")
                .label()
                .is_some_and(|label| label.contains("Timing met") && label.contains("WNS")),
            "expected the previous timing report details"
        );
        assert!(
            window
                .find("summary-utilization-0")
                .label()
                .is_some_and(|label| label.contains("LUT 26 / 20800 (0.1%)")),
            "expected the previous LUT utilization details"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_severity_label_column_scales_with_font_size(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let top_text = "module alchitry_top (input clk, output led[8]) {\n    sig err_sig[4]\n    sig warn_sig[4]\n    always {\n        led = 8b0\n        err_sig = 4b0\n        warn_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";
    fs::write(&top_path, top_text).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);

        // The app theme sets the rem size, so the severity label column has to scale:
        // "Warning" must stay on a single line.
        let rem = window.rem_size();
        assert_eq!(rem, px(18.), "expected the app's font size");
        let mut checked = 0;
        let mut index = 0usize;
        while let Some(label) = window.try_find(("summary-problem-label", index)) {
            checked += 1;
            assert!(
                label.bounds().size.height < rem * 1.6,
                "severity label {index} wrapped onto multiple lines: {:?}",
                label.bounds()
            );
            index += 1;
        }
        assert!(checked > 0, "expected summary problem rows to render");
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_tab_overflows_and_scrolls(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let mut top_text = String::from("module alchitry_top (input clk, output led[8]) {\n");
    // Every unused signal produces one warning, so the diagnostic list
    // comfortably overflows the summary panel.
    for index in 0..40 {
        top_text.push_str(&format!("    sig unused_{index}\n"));
    }
    top_text.push_str("    always {\n        led = 8b0\n    }\n}\n");
    fs::write(&top_path, top_text).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);

        // With 40 warnings the rows extend past the visible summary area, so
        // the whole tab must scroll to reach them.
        let region = window.find("project-summary-region").bounds();
        let summary = window.find("project-summary").bounds();
        assert_eq!(summary.top(), region.top());
        assert_eq!(summary.bottom(), region.bottom());
        assert_eq!(summary.left(), region.left());
        assert_eq!(summary.right(), region.right());
        let mut last_row = None;
        let mut index = 0usize;
        while let Some(row) = window.try_find(("summary-problem", index)) {
            last_row = Some(row.bounds());
            index += 1;
        }
        assert!(index >= 40, "expected one row per warning, got {index}");
        let last_row = last_row.unwrap();
        assert!(
            last_row.top() > summary.bottom(),
            "expected the summary tab to overflow: last row={last_row:?}, summary={summary:?}"
        );

        // Scrolling the summary moves both its header and diagnostic rows.
        let build_status = window.find("summary-build-status").bounds();
        let first_row = window
            .try_find(("summary-problem", 0usize))
            .expect("first problem row should render")
            .bounds();
        window.scroll(
            "project-summary",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-400.))),
            cx,
        );
        window.render_frame(cx);
        let scrolled_build_status = window.find("summary-build-status").bounds();
        let scrolled_first = window
            .try_find(("summary-problem", 0usize))
            .expect("first problem row should still render")
            .bounds();
        assert!(
            scrolled_build_status.top() < build_status.top() - px(100.),
            "expected the summary header to scroll: before={build_status:?}, after={scrolled_build_status:?}"
        );
        assert!(
            scrolled_first.top() < first_row.top() - px(100.),
            "expected the diagnostic rows to scroll: before={first_row:?}, after={scrolled_first:?}"
        );
        let header_scroll = build_status.top() - scrolled_build_status.top();
        let row_scroll = first_row.top() - scrolled_first.top();
        assert!(
            header_scroll >= row_scroll - px(2.) && header_scroll <= row_scroll + px(2.),
            "expected the header and first row to move together: header scroll={header_scroll:?}, row scroll={row_scroll:?}"
        );
        let scrolled_region = window.find("project-summary-region").bounds();
        let scrolled_summary = window.find("project-summary").bounds();
        assert_eq!(scrolled_region.top(), region.top());
        assert_eq!(scrolled_region.bottom(), region.bottom());
        assert_eq!(scrolled_summary.top(), summary.top());
        assert_eq!(scrolled_summary.bottom(), summary.bottom());
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_smooth_scrolls_on_wheel_input(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let mut top_text = String::from("module alchitry_top (input clk, output led[8]) {\n");
    for index in 0..40 {
        top_text.push_str(&format!("    sig unused_{index}\n"));
    }
    top_text.push_str("    always {\n        led = 8b0\n    }\n}\n");
    fs::write(&top_path, top_text).unwrap();

    let (window_handle, shell) = workspace(cx);
    let scroll_handle = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
            shell.update(cx, |shell, cx| {
                shell.output_dock_area.update(cx, |area, cx| {
                    area.select_panel(summary_id, window, cx);
                });
            });
            window.render_frame(cx);
            shell
                .read(cx)
                .summary_panel
                .read(cx)
                .scroll
                .scroll_handle()
                .clone()
        })
        .unwrap();

    let target_y = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let max_y = f64::from(f32::from(scroll_handle.max_offset().y));
            assert!(
                max_y > 100.0,
                "expected project summary to overflow vertically, got max_offset.y={max_y}"
            );
            assert_eq!(scroll_handle.offset().y, px(0.));

            let bounds = window.find("project-summary-region").bounds();
            let line_height = f64::from(f32::from(window.line_height()));
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: bounds.center(),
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
                "project summary: expected smooth partial first step between 0 and {target_y}, got {first_y}"
            );
            target_y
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
            "project summary: scroll moved backwards ({current_y} > {prev_y})"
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
        "project summary: expected multiple smooth animation steps"
    );
    assert!(
        (prev_y - target_y).abs() < 0.5,
        "project summary: expected smooth scroll to settle near {target_y}, got {prev_y}"
    );
}

#[gpui_kit::test]
fn settings_window_smooth_scrolls_on_wheel_input(cx: &mut TestAppContext) {
    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let settings = window.find_by_label("Settings…");
        window.click(settings.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let settings_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    let (initial_top, target_scroll) = cx
        .update_window(settings_window, |_, window, cx| {
            window.render_frame(cx);
            window.click("settings-section-open-source", cx);
            window.render_frame(cx);

            let region = window.find("settings-scroll-region").bounds();
            let form = window.find("settings-form").bounds();
            let max_scroll = f64::from(f32::from(form.size.height - region.size.height));
            assert!(
                max_scroll > 100.0,
                "expected Open Source settings to overflow vertically, max scroll was {max_scroll}"
            );
            let initial_top = f64::from(f32::from(form.top()));
            let line_height = f64::from(f32::from(window.line_height()));
            let target_scroll = (3.0 * line_height).min(max_scroll);

            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: region.center(),
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);

            let first_top = f64::from(f32::from(window.find("settings-form").bounds().top()));
            let first_scroll = initial_top - first_top;
            assert!(
                first_scroll > 0.0 && first_scroll < target_scroll - 1.0,
                "settings: expected a smooth partial first step toward {target_scroll}, got {first_scroll}"
            );
            (initial_top, target_scroll)
        })
        .unwrap();

    let mut previous_scroll = 0.0;
    let mut saw_intermediate = false;
    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        let current_scroll = cx
            .update_window(settings_window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.render_frame(cx);
                let form_top = f64::from(f32::from(window.find("settings-form").bounds().top()));
                initial_top - form_top
            })
            .unwrap();
        assert!(
            current_scroll + 0.01 >= previous_scroll,
            "settings: scroll moved backwards ({current_scroll} < {previous_scroll})"
        );
        if current_scroll > previous_scroll + 0.5 && current_scroll < target_scroll - 0.5 {
            saw_intermediate = true;
        }
        previous_scroll = current_scroll;
        if (current_scroll - target_scroll).abs() < 0.3 {
            break;
        }
    }

    assert!(
        saw_intermediate,
        "settings: expected multiple smooth animation steps"
    );
    assert!(
        (previous_scroll - target_scroll).abs() < 0.5,
        "settings: expected smooth scroll to settle near {target_scroll}, got {previous_scroll}"
    );
}

#[gpui_kit::test]
fn line_wrap_toggles_for_editor_and_build_log_and_persists(cx: &mut TestAppContext) {
    use crate::{
        settings::LineWrapTarget,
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
        let start = std::time::Instant::now();
        for width in [960., 820., 680., 900., 740., 1040.] {
            cx.simulate_window_resize(window_handle.into(), size(px(width), px(720.)));
            cx.update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
            })
            .unwrap();
        }
        start.elapsed()
    };

    let minimap_elapsed = measure_resizes(cx);
    assert!(
        minimap_elapsed < std::time::Duration::from_secs(2),
        "resizing with line-wrap + minimap took too long: {minimap_elapsed:?}"
    );
}

#[gpui_kit::test]
fn shortcuts_settings_search_record_conflict_clear_reset_and_persist(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    let mod_key = |key: &str| {
        if cfg!(target_os = "macos") {
            format!("cmd-{key}")
        } else {
            format!("ctrl-{key}")
        }
    };
    let save_default = mod_key("s");
    let undo_default = mod_key("z");
    let custom_wrap = mod_key("shift-w");
    let custom_undo = mod_key("u");

    let editor = cx
        .update_window(main_window.into(), |_, window, cx| {
            let editor = shell.update(cx, |shell, cx| {
                shell.settings_store = SettingsStore::load_from(settings_file.clone());
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.editor_panels[0].panel.read(cx).editor.clone()
            });
            window.render_frame(cx);
            window.click("application-menu", cx);
            let item = window.find_by_label("Settings…");
            window.click(item.path().last().unwrap().clone(), cx);
            editor
        })
        .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");

    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-shortcuts-search").is_some());
        assert!(
            window
                .try_find("settings-shortcut-row-file.open_project")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-shortcut-row-editor.undo")
                .is_some()
        );

        // Search filters rows by name.
        window.click("settings-shortcuts-search", cx);
        window.input("Toggle Editor Line Wrap", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-row-view.toggle_editor_line_wrap")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-shortcut-row-file.open_project")
                .is_none()
        );

        // Start recording, cancel with Escape, then test invalid bare key feedback.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_none()
        );

        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press("a", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_some()
        );

        // Assign the same shortcut as Save All Files to verify conflict detection.
        window.press(&save_default, cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-recording-error")
                .is_none()
        );
        assert!(
            window
                .try_find("settings-shortcut-conflict-view.toggle_editor_line_wrap")
                .is_some()
        );

        // Reassign to a unique shortcut; conflict should clear.
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-shortcut-conflict-view.toggle_editor_line_wrap")
                .is_none()
        );

        // Filter to Undo and rebind a built-in editor shortcut.
        window.click("settings-shortcuts-search", cx);
        window.press(&mod_key("a"), cx);
        window.press("backspace", cx);
        window.input("Undo", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-record-editor.undo", cx);
        window.render_frame(cx);
        window.press(&custom_undo, cx);
        window.render_frame(cx);

        // Filter to Open Project and clear its default binding.
        window.click("settings-shortcuts-search", cx);
        window.press(&mod_key("a"), cx);
        window.press("backspace", cx);
        window.input("Open Project", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-clear-file.open_project", cx);
        window.render_frame(cx);

        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file.clone());
    assert_eq!(
        reloaded
            .settings()
            .shortcuts
            .get("view.toggle_editor_line_wrap"),
        Some(&Some(custom_wrap.clone()))
    );
    assert_eq!(
        reloaded.settings().shortcuts.get("editor.undo"),
        Some(&Some(custom_undo.clone()))
    );
    assert_eq!(
        reloaded.settings().shortcuts.get("file.open_project"),
        Some(&None)
    );

    // Verify the custom workspace shortcut and custom editor shortcut both take effect live.
    cx.update_window(main_window.into(), |_, window, cx| {
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);

        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            shell.read(cx).shared.editor_line_wrap.get(),
            "custom workspace shortcut should toggle editor line wrap"
        );

        // Edit the buffer, verify old Undo shortcut no longer triggers, and new Undo shortcut does.
        let before = editor.read(cx).value().to_string();
        editor.update(cx, |state, cx| {
            state.replace_text_in_range(
                Some(before.len()..before.len()),
                "\n// edited",
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert!(editor.read(cx).value().ends_with("// edited"));

        window.press(&undo_default, cx);
        window.render_frame(cx);
        assert!(
            editor.read(cx).value().ends_with("// edited"),
            "old default Undo shortcut should no longer undo after rebinding"
        );

        window.press(&custom_undo, cx);
        window.render_frame(cx);
        assert_eq!(
            editor.read(cx).value().to_string(),
            before,
            "custom Undo shortcut should undo the edit"
        );

        // Re-open Settings and reset all shortcuts back to defaults.
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should re-open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        window.click("settings-shortcuts-reset-all", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert!(reloaded.settings().shortcuts.is_empty());

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        let wrap_before = shell.read(cx).shared.editor_line_wrap.get();
        window.press(&custom_wrap, cx);
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).shared.editor_line_wrap.get(),
            wrap_before,
            "removed custom shortcut should no longer fire after reset"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortcuts_settings_cancel_discards_unsaved_changes(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);
    let custom_wrap = if cfg!(target_os = "macos") {
        "cmd-shift-w"
    } else {
        "ctrl-shift-w"
    };

    let editor = cx
        .update_window(main_window.into(), |_, window, cx| {
            let editor = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                shell.editor_panels[0].panel.read(cx).editor.clone()
            });
            window.render_frame(cx);
            window.click("application-menu", cx);
            let item = window.find_by_label("Settings…");
            window.click(item.path().last().unwrap().clone(), cx);
            editor
        })
        .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        window.click("settings-shortcuts-search", cx);
        window.input("Toggle Editor Line Wrap", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-record-view.toggle_editor_line_wrap", cx);
        window.render_frame(cx);
        window.press(custom_wrap, cx);
        window.render_frame(cx);
        window.click("cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        assert!(!shell.read(cx).shared.editor_line_wrap.get());
        window.press(custom_wrap, cx);
        window.render_frame(cx);
        assert!(
            !shell.read(cx).shared.editor_line_wrap.get(),
            "canceled shortcut edit must not become active"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn next_and_previous_tab_shortcuts_cycle_tabs_and_are_customizable(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (main_window, shell) = workspace(cx);

    let (file_a, file_b, file_c) = cx
        .update_window(main_window.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let mut files: Vec<_> = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .map(|doc| doc.id)
                    .collect();
                assert!(
                    files.len() >= 3,
                    "base project should have at least 3 files"
                );
                let a = files.remove(0);
                let b = files.remove(0);
                let c = files.remove(0);
                shell.open_file(a, window, cx).unwrap();
                shell.open_file(b, window, cx).unwrap();
                shell.open_file(c, window, cx).unwrap();
                shell.open_file(a, window, cx).unwrap();
                (a, b, c)
            })
        })
        .unwrap();

    // Default ctrl-tab / ctrl-shift-tab cycle forward and backward with wrap-around.
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_a));

        window.press("ctrl-shift-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));

        window.press("ctrl-shift-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        // Open Settings and rebind Next Tab to ctrl-pagedown.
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
        window.click("settings-section-shortcuts", cx);
        window.render_frame(cx);
        window.click("settings-shortcuts-search", cx);
        window.input("Next Tab", cx);
        window.render_frame(cx);
        window.click("settings-shortcut-record-view.next_tab", cx);
        window.render_frame(cx);
        window.press("ctrl-pagedown", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        let active_editor = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == file_b)
            .unwrap()
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&active_editor.focus_handle(cx), cx);
        window.render_frame(cx);

        // Old default ctrl-tab no longer switches tabs.
        window.press("ctrl-tab", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_b));

        // New custom shortcut switches to the next tab.
        window.press("ctrl-pagedown", cx);
        window.render_frame(cx);
        assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file_c));
    })
    .unwrap();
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
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "60 scroll frames took too long: {elapsed:?}"
    );
}

#[gpui_kit::test]
fn load_progress_stays_in_status_bar_pill_and_preserves_build_log(cx: &mut TestAppContext) {
    use crate::jobs::{JobEvent, JobHandle, LoadEvent, LoadFailureKind, LoadTarget};
    use alchitry_interface::LoadStage;

    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::AuV2T35).unwrap();
    let (window_handle, shell) = workspace(cx);

    let (tx, job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.job_output.borrow_mut() = vec![
                "[Vivado] write_bitstream completed".to_owned(),
                "Timing constraints met".to_owned(),
            ];
            shell.load_status = Some(crate::workspace::load_status::LoadUiState::new_starting(
                Some(Board::AuV2T35),
                LoadTarget::Flash,
            ));
            shell.launch_load_job(job, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    tx.send_blocking(JobEvent::Load(LoadEvent::Started {
        board: Some(Board::AuV2T35),
        target: LoadTarget::Flash,
        file_name: Some("au_v2_35t.bin".to_owned()),
        total_bytes: Some(1024 * 1024),
    }))
    .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::Stage(LoadStage::ProgrammingFlash {
        total_bytes: 1024 * 1024,
    })))
    .unwrap();
    tx.send_blocking(JobEvent::Load(LoadEvent::Progress {
        current: 512 * 1024,
        total: 1024 * 1024,
    }))
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let status_bar = window.find("workspace-status-bar").bounds();
        let pill = window.find("status-bar-load-pill");
        assert!(pill.visible());
        assert!(pill.label().unwrap().contains("Program flash"));
        assert!(pill.label().unwrap().contains("50%"));
        assert!(pill.bounds().top() >= status_bar.top());
        assert!(pill.bounds().bottom() <= status_bar.bottom());

        // Popover automatically opens when the load starts.
        let popover = window.find("load-status-popover");
        assert!(popover.visible());
        assert!(popover.label().unwrap().contains("Loading to Flash"));

        // Existing build log lines remain completely untouched.
        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(
            output,
            vec![
                "[Vivado] write_bitstream completed".to_owned(),
                "Timing constraints met".to_owned(),
            ]
        );
    })
    .unwrap();

    // Completing the load updates the pill, collapses the popover, and still preserves the build log.
    tx.send_blocking(JobEvent::Load(LoadEvent::Succeeded {
        message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
    }))
    .unwrap();
    tx.send_blocking(JobEvent::Finished {
        message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
        success: true,
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let pill = window.find("status-bar-load-pill");
        assert!(pill.label().unwrap().contains("Loaded to flash"));
        assert!(window.try_find("load-status-popover").is_none());

        // Re-opening the popover shows completion without a Serial Terminal button.
        window.click("status-bar-load-pill", cx);
        window.render_frame(cx);
        assert!(window.find("load-status-popover").visible());
        assert!(window.try_find("load-popover-serial").is_none());

        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0], "[Vivado] write_bitstream completed");
    })
    .unwrap();

    // A failure automatically opens the popover with actionable recovery and does not touch the build log.
    let (fail_tx, fail_job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.load_status = Some(crate::workspace::load_status::LoadUiState::new_starting(
                Some(Board::AuV2T35),
                LoadTarget::Flash,
            ));
            shell.launch_load_job(fail_job, window, cx);
        });
    })
    .unwrap();
    fail_tx
        .send_blocking(JobEvent::Load(LoadEvent::Failed {
            kind: LoadFailureKind::MissingBitstream,
            title: "No bitstream built".to_owned(),
            summary: "Build the project first.".to_owned(),
            detail: None,
        }))
        .unwrap();
    fail_tx
        .send_blocking(JobEvent::Failed("Build the project first.".to_owned()))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.find("load-status-popover").visible());
        assert!(
            window
                .find("status-bar-load-pill")
                .label()
                .unwrap()
                .contains("Build required")
        );
        let output = shell.read(cx).shared.job_output.borrow().clone();
        assert_eq!(output.len(), 2);
    })
    .unwrap();
}

#[gpui_kit::test]
fn status_bar_board_pill_switches_boards_and_explains_disabled_boards(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();

    // Register a Vivado IP core so iCE40 boards become incompatible with a clear reason.
    let project_dir = project_path.parent().unwrap();
    fs::create_dir_all(project_dir.join("ip")).unwrap();
    fs::write(
        project_dir.join("ip/clk_wiz_0.luc"),
        "module clk_wiz_0 (input clk_in1, output clk_out1) {\n    always {\n        clk_out1 = clk_in1\n    }\n}\n",
    )
    .unwrap();
    fs::write(project_dir.join("ip/clk_wiz_0.xci"), "<ipxact:component/>").unwrap();
    let mut alp: serde_json::Value =
        serde_json::from_slice(&fs::read(&project_path).unwrap()).unwrap();
    alp["project"]["ipCores"] = serde_json::json!([
        {
            "name": "clk_wiz_0",
            "stub": { "type": "DiskFile", "path": "ip/clk_wiz_0.luc" },
            "files": [ { "path": "ip/clk_wiz_0.xci" } ]
        }
    ]);
    fs::write(&project_path, serde_json::to_vec_pretty(&alp).unwrap()).unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);

        let status_bar = window.find("workspace-status-bar").bounds();
        let pill = window.find("status-bar-board-pill");
        assert!(pill.visible());
        assert_eq!(pill.label().as_deref(), Some("Target board: Alchitry Au"));
        assert!(pill.bounds().top() >= status_bar.top());
        assert!(pill.bounds().bottom() <= status_bar.bottom());

        // Clicking opens the target board picker popup.
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        assert!(window.find("board-picker-popover").visible());

        // Disabled iCE40 board explains why it is incompatible and ignores clicks.
        let cu_v2 = window.find("board-picker-option-cu-v2");
        let cu_label = cu_v2.label().unwrap();
        assert!(
            cu_label.contains("clk_wiz_0") && cu_label.contains("iCE40"),
            "unexpected disabled board label: {cu_label}"
        );
        window.click("board-picker-option-cu-v2", cx);
        window.render_frame(cx);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .and_then(|session| session.info.board),
            Some(Board::Au)
        );
    })
    .unwrap();

    // On a project without IP cores, clicking a compatible board switches immediately.
    let (_plain_dir, plain_project) = project();
    set_project_board(&plain_project, Board::Au).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, plain_project, window, cx);
        });
        window.render_frame(cx);
        window.click("status-bar-board-pill", cx);
        window.render_frame(cx);
        window.click("board-picker-option-au-v2-35t", cx);
        window.render_frame(cx);
        assert!(window.try_find("board-picker-popover").is_none());
        assert_eq!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .and_then(|session| session.info.board),
            Some(Board::AuV2T35)
        );
        assert_eq!(
            window.find("status-bar-board-pill").label().as_deref(),
            Some("Target board: Alchitry Au V2 35T")
        );

        // Changing FPS width (1 digit vs 3 digits) must not shift the board pill.
        let initial_pill_bounds = window.find("status-bar-board-pill").bounds();
        for fps in [9, 60, 144, 240] {
            shell.update(cx, |shell, _| {
                shell.displayed_fps.fps = fps;
            });
            window.render_frame(cx);
            assert_eq!(
                window.find("status-bar-board-pill").bounds(),
                initial_pill_bounds,
                "board pill shifted when FPS changed to {fps}"
            );
        }
    })
    .unwrap();
}
