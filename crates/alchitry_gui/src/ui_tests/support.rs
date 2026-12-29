use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

use alchitry_library::list_templates;
use gpui_kit::{
    AppContext, Axis, Context, Entity, TestAppContext, WindowHandle,
    base::Root,
    component::dock::{PaneNode, PaneRef, PanelId},
    px, size,
};

use crate::{services::project::ProjectSession, workspace::WorkspaceShell};

pub(super) struct TestDirectory(pub(super) PathBuf);

impl TestDirectory {
    pub(super) fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "alchitry-gui-ui-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let path = alchitry_toolchain::canonicalize_path(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn workspace(cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<WorkspaceShell>) {
    workspace_at_width(cx, 1400.)
}

pub(super) fn workspace_at_width(
    cx: &mut TestAppContext,
    width: f32,
) -> (WindowHandle<Root>, Entity<WorkspaceShell>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::LabsTheme::dark().apply(cx);
        crate::workspace::register_keybindings(cx);
    });
    workspace_with_width(cx, width)
}

pub(super) fn workspace_with_width(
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

pub(super) fn project() -> (TestDirectory, PathBuf) {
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

pub(super) fn open_project_for_ui_test(
    shell: &mut WorkspaceShell,
    path: PathBuf,
    window: &mut gpui_kit::Window,
    cx: &mut Context<WorkspaceShell>,
) {
    let mut session = ProjectSession::open(path).unwrap();
    // Other tests cover background analysis event delivery; these tests
    // exercise the UI directly.
    drop(session.analysis.take_events());
    shell.set_session(session, window, cx);
}

pub(super) fn has_split_axis(node: &PaneNode, target: Axis, panels: &[PanelId]) -> bool {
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

pub(super) fn tab_group_panels(node: &PaneNode, target: PanelId) -> Option<Vec<PanelId>> {
    match node.kind() {
        PaneRef::Tabs { panels, .. } if panels.contains(&target) => Some(panels.to_vec()),
        PaneRef::Tabs { .. } => None,
        PaneRef::Split { children, .. } => children
            .iter()
            .find_map(|child| tab_group_panels(child, target)),
    }
}

pub(super) fn double_click(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestWindowExt as _;

    let center = window.find(id).bounds().center();
    for click_count in [1, 2] {
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: center,
                modifiers: Default::default(),
                click_count,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: center,
                modifiers: Default::default(),
                click_count,
            }),
            cx,
        );
    }
}
