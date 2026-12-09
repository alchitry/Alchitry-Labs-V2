use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use gpui_kit::{
    AppContext, Context, Entity, Focusable, Keystroke, TestAppContext, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    language,
    project::ProjectSession,
    workspace::{SplitOrientation, WorkspaceShell},
};
use alchitry_library::list_templates;
use alchitry_project::Language;
use gpui_kit::component::ActiveTheme;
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
    let (panel, editors) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let project_bounds = window.find("project-region").bounds();
            let output_bounds = window.find("output-region").bounds();
            assert!(output_bounds.origin.y > project_bounds.origin.y);
            assert!(output_bounds.size.width > project_bounds.size.width);
            window.click(format!("project-file-{}", file.0), cx);
            assert_eq!(*shell.read(cx).shared.active_file.borrow(), Some(file));
            window.click("split-horizontal", cx);
            let panel = shell.read(cx).editor_panel.clone();
            let editors = panel.read(cx).editors.get(&file).unwrap().clone();
            assert_eq!(editors.len(), 2);
            assert!(panel.read(cx).split == Some(SplitOrientation::Horizontal));
            assert!(window.find_by_label("Primary source editor").visible());
            window.focus(&editors[0].focus_handle(cx), cx);
            window.render_frame(cx);
            assert_eq!(
                window.find_by_label("Primary source editor").focused(),
                Some(true)
            );
            (panel, editors)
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
        window.click("split-vertical", cx);
        assert!(panel.read(cx).split == Some(SplitOrientation::Vertical));
        window.click("close-split", cx);
        assert_eq!(panel.read(cx).editors.get(&file).unwrap().len(), 1);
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
            let panel = shell.read(cx).editor_panel.clone();
            let editor = panel.read(cx).editors.get(&file).unwrap()[0].clone();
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
            let handler = language::show_document_handler(shared.clone(), panel.downgrade());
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
