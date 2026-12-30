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
    let path = alchitry_library::create_project(
        &template.id,
        "Harness Project",
        template.compatible_boards[0],
        directory.0.join("project"),
    )
    .unwrap();
    (directory, path)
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

/// Clicks an already-rendered element using a single trailing `render_frame`
/// instead of the 4 intermediate frames performed by `gpui_kit`'s default `click`.
#[allow(dead_code)]
pub(super) fn fast_click(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestWindowExt as _;

    let id = id.into();
    let center = if let Some(found) = window.try_find(id.clone()) {
        found.bounds().center()
    } else {
        window.render_frame(cx);
        window.find(id).bounds().center()
    };
    let modifiers = window.modifiers();
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseMoveEvent {
            position: center,
            pressed_button: None,
            modifiers,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
            button: gpui_kit::MouseButton::Left,
            position: center,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseUpEvent {
            button: gpui_kit::MouseButton::Left,
            position: center,
            modifiers,
            click_count: 1,
        }),
        cx,
    );
    window.render_frame(cx);
}

/// Dispatches a single keystroke and renders one frame afterward.
#[allow(dead_code)]
pub(super) fn fast_press(window: &mut gpui_kit::Window, key: &str, cx: &mut gpui_kit::App) {
    use gpui_kit::test::TestWindowExt as _;

    let key = gpui_kit::Keystroke::parse_with_os(key, cx.platform_info().os)
        .unwrap_or_else(|error| panic!("invalid test keystroke: {error}"));
    let key = if matches!(key.key.as_str(), "enter" | "tab") {
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyDownEvent {
                keystroke: key.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
        key
    } else {
        let key = key.with_simulated_ime();
        window.dispatch_keystroke(key.clone(), cx);
        key
    };
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyUpEvent { keystroke: key }),
        cx,
    );
    window.render_frame(cx);
}

/// Types text into the currently focused input via real GPUI keystrokes,
/// rendering a single frame once all characters are dispatched.
#[allow(dead_code)]
pub(super) fn fast_input(window: &mut gpui_kit::Window, text: &str, cx: &mut gpui_kit::App) {
    use gpui_kit::test::TestWindowExt as _;

    let os = cx.platform_info().os;
    for character in text.chars() {
        let s = character.to_string();
        let mut key = gpui_kit::Keystroke::parse_with_os(&s, os)
            .expect("a Unicode character is a valid GPUI keystroke");
        key.key_char = Some(s);
        window.dispatch_keystroke(key, cx);
    }
    window.render_frame(cx);
}

/// Clicks an input, selects all, clears it, types `text`, and renders a single frame.
#[allow(dead_code)]
pub(super) fn fast_replace_input(
    window: &mut gpui_kit::Window,
    id: impl Into<gpui_kit::ElementId>,
    text: &str,
    cx: &mut gpui_kit::App,
) {
    use gpui_kit::test::TestWindowExt as _;

    let id = id.into();
    let center = if let Some(found) = window.try_find(id.clone()) {
        found.bounds().center()
    } else {
        window.render_frame(cx);
        window.find(id).bounds().center()
    };
    let modifiers = window.modifiers();
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseMoveEvent {
            position: center,
            pressed_button: None,
            modifiers,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
            button: gpui_kit::MouseButton::Left,
            position: center,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
        cx,
    );
    window.dispatch_event(
        gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseUpEvent {
            button: gpui_kit::MouseButton::Left,
            position: center,
            modifiers,
            click_count: 1,
        }),
        cx,
    );

    let os = cx.platform_info().os;
    let select_all = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    for key_str in [select_all, "backspace"] {
        let key = gpui_kit::Keystroke::parse_with_os(key_str, os)
            .unwrap_or_else(|error| panic!("invalid test keystroke: {error}"))
            .with_simulated_ime();
        window.dispatch_keystroke(key.clone(), cx);
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyUpEvent { keystroke: key }),
            cx,
        );
    }

    for character in text.chars() {
        let s = character.to_string();
        let mut key = gpui_kit::Keystroke::parse_with_os(&s, os)
            .expect("a Unicode character is a valid GPUI keystroke");
        key.key_char = Some(s);
        window.dispatch_keystroke(key, cx);
    }
    window.render_frame(cx);
}
