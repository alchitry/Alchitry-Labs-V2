use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use gpui_kit::{
    AppContext, Axis, Context, Entity, Focusable, Keystroke, MouseButton, TestAppContext,
    VisualTestContext, WindowHandle,
    base::{Placement, Root},
    component::{
        ActiveTheme,
        dock::{BasePanel, DockPlacement, InsertTarget, PaneNode, PaneRef, Panel, PanelId},
    },
    px, size,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};

use crate::{language, project::ProjectSession, workspace::WorkspaceShell};
use alchitry_library::list_templates;
use alchitry_project::{Language, NewFileKind, create_project_file};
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
    let mut shell = None;
    let window = cx.open_window(
        size(px(1400.), px(900.)),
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

#[gpui_kit::test]
fn project_tree_split_editing_and_save_use_real_controls(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let (file, source_path, initial) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let shared = &shell.read(cx).shared;
            let documents = shared.documents.borrow();
            let document = documents
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .unwrap();
            (document.id, document.path.clone(), document.text.clone())
        })
        .unwrap();
    let editors = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let project_bounds = window.find("project-region").bounds();
            let output_bounds = window.find("output-region").bounds();
            assert!(output_bounds.origin.y > project_bounds.origin.y);
            assert!(output_bounds.size.width > project_bounds.size.width);
            assert!(window.try_find_by_label("Editor").is_none());

            window.click(format!("project-file-{}", file.0), cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file));
            assert!(window.find(format!("editor-tab-{}", file.0)).visible());

            window.click("split-horizontal", cx);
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
        assert_ne!(editors[0].read(cx).value().as_ref(), initial);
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
        window.click("save-files", cx);
        assert_eq!(fs::read_to_string(&source_path).unwrap(), text);
        assert!(
            !shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(file)
                .unwrap()
                .dirty
        );
        window.click("close-split", cx);
        assert_eq!(
            shell
                .read(cx)
                .editor_panels
                .iter()
                .filter(|entry| entry.panel.read(cx).file == file)
                .count(),
            1
        );
        window.click("split-vertical", cx);
        let matching_panels = shell
            .read(cx)
            .editor_panels
            .iter()
            .filter(|entry| entry.panel.read(cx).file == file)
            .map(|entry| PanelId::from(entry.panel.entity_id()))
            .collect::<Vec<_>>();
        assert_eq!(matching_panels.len(), 2);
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
        window.click("close-split", cx);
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
fn file_creation_registers_a_first_class_tab_and_preserves_dirty_documents(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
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
    let (source_after, created_file, source_panel_id, created_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.open_file(source_file, window, cx);
                assert!(
                    shell
                        .shared
                        .documents
                        .borrow_mut()
                        .update_text(source_file, dirty_text.clone())
                );
                shell.new_file_kind = Some(NewFileKind::Lucid);
                shell.new_file_name_input.update(cx, |input, cx| {
                    input.set_value("created_module", window, cx);
                });
            });
            window.render_frame(cx);
            window.click("create-project-file", cx);
            window.render_frame(cx);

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
            shell.new_file_kind = Some(NewFileKind::Lucid);
            shell.new_file_name_input.update(cx, |input, cx| {
                input.set_value("created_module", window, cx);
            });
        });
        window.render_frame(cx);
        window.click("create-project-file", cx);
        assert!(
            shell
                .read(cx)
                .new_file_error
                .as_deref()
                .is_some_and(|error| error.contains("already registered")),
            "duplicate creation error was {:?}",
            shell.read(cx).new_file_error
        );
        assert_eq!(
            fs::read_to_string(path.parent().unwrap().join("source/created_module.luc")).unwrap(),
            "module created_module () {\n}\n"
        );
    })
    .unwrap();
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
fn project_creation_validation_and_theme_actions_are_visible(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("new-project", cx);
        assert!(shell.read(cx).show_create_project);
        window.click("create-project", cx);
        assert_eq!(
            shell.read(cx).shared.status.borrow().as_str(),
            "Choose a destination folder first."
        );
        window.click("cancel-create", cx);
        assert!(!shell.read(cx).show_create_project);
        window.click("application-menu", cx);
        let item = window.find_by_label("Light Theme");
        assert!(item.visible());
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.update(|cx| {
        assert_eq!(cx.theme().background, gpui_kit::rgb(0xcccccc).into());
    });
}

#[gpui_kit::test]
fn moving_and_splitting_editor_tabs_preserves_project_panel_width(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    let (first_file, second_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path, window, cx)
            });
            let documents = shell.read(cx).shared.documents.borrow();
            let mut ids = documents
                .iter()
                .filter(|document| document.language == Language::Lucid)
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
                    document.language == Language::Lucid && Some(document.id) != active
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
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        window.click("open-settings", cx);
        assert!(shell.read(cx).show_settings);
        assert!(window.try_find("settings-form").is_some());

        // Invalid path should surface a validation error and keep settings open.
        shell.update(cx, |shell, cx| {
            shell.vivado_path_input.update(cx, |input, cx| {
                input.set_value(
                    directory
                        .0
                        .join("missing-vivado")
                        .to_string_lossy()
                        .into_owned(),
                    window,
                    cx,
                );
            });
        });
        window.render_frame(cx);
        window.click("save-settings", cx);
        assert!(shell.read(cx).show_settings);
        assert!(shell.read(cx).settings_error.is_some());

        // Valid paths should save, persist to disk, and close the form.
        shell.update(cx, |shell, cx| {
            shell.vivado_path_input.update(cx, |input, cx| {
                input.set_value(vivado_dir.to_string_lossy().into_owned(), window, cx);
            });
            shell.icecube_path_input.update(cx, |input, cx| {
                input.set_value(icecube_dir.to_string_lossy().into_owned(), window, cx);
            });
            shell.icecube_license_input.update(cx, |input, cx| {
                input.set_value(license.to_string_lossy().into_owned(), window, cx);
            });
        });
        window.render_frame(cx);
        window.click("save-settings", cx);
        assert!(!shell.read(cx).show_settings);
        assert!(shell.read(cx).settings_error.is_none());

        let reloaded = SettingsStore::load_from(settings_file.clone());
        let config = reloaded.settings().to_build_config();
        assert_eq!(config.vivado_path.as_deref(), Some(vivado_dir.as_path()));
        assert_eq!(config.icecube_path.as_deref(), Some(icecube_dir.as_path()));
        assert_eq!(config.icecube_license.as_deref(), Some(license.as_path()));

        // Reopening Settings populates fields, and Clear empties them.
        window.click("open-settings", cx);
        assert_eq!(
            shell.read(cx).vivado_path_input.read(cx).value().as_str(),
            vivado_dir.to_string_lossy().as_ref()
        );
        window.click("settings-vivado-clear", cx);
        assert_eq!(
            shell.read(cx).vivado_path_input.read(cx).value().as_str(),
            ""
        );
        window.click("cancel-settings", cx);
        assert!(!shell.read(cx).show_settings);
        // Cancelling did not overwrite the saved Vivado path.
        assert_eq!(
            shell
                .read(cx)
                .settings_store
                .settings()
                .vivado_path
                .as_deref(),
            Some(vivado_dir.as_path())
        );
    })
    .unwrap();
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
            window.render_frame(cx);
            shell.read(cx).output_panel.read(cx).editor.clone()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let output_snapshot = window.find_by_label("Output");
        assert!(output_snapshot.visible());

        // Focus output and verify read-only rejects typed edits.
        let focus_handle = output_editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        let before = output_editor.read(cx).value().to_string();
        assert!(before.starts_with("Build complete\nline 00:"));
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
            shell.read(cx).project_panel.read(cx).scroll_handle.clone()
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
            (status_bounds.size.height - px(26.)).abs() <= px(0.5),
            "expected 26px status bar, got {status_bounds:?}"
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
            (status_bounds.size.height - px(26.)).abs() <= px(0.5),
            "expected 26px status bar after resize, got {status_bounds:?}"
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
    let (top_id, helper_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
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
                    .is_none()
            );

            window.click("project-folder-group:Sources", cx);
            window.render_frame(cx);
            assert!(
                !shell
                    .read(cx)
                    .project_panel
                    .read(cx)
                    .is_folder_collapsed("group:Sources")
            );
            assert!(
                window
                    .try_find(format!("project-file-{}", helper_id.0))
                    .is_some()
            );
            (top_id, helper_id)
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
        let diagnostics = editor.read(cx).diagnostics().expect("editor diagnostics");
        assert!(
            !diagnostics.is_empty(),
            "expected editor diagnostics to be populated for broken Lucid file"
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
        #[cfg(target_os = "macos")]
        window.press("cmd-shift-f", cx);
        #[cfg(not(target_os = "macos"))]
        window.press("ctrl-shift-f", cx);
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
