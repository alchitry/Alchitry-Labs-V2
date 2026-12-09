use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
    },
    *,
};

use super::{SharedWorkspace, WorkspaceShell};

pub(crate) struct ProjectPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
    pub(super) shell: WeakEntity<WorkspaceShell>,
}

impl EventEmitter<PanelEvent> for ProjectPanel {}

impl Focusable for ProjectPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProjectPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.shared.session.borrow();
        let mut content = div().flex().flex_col().gap_1().p_3().text_sm();
        if let Some(session) = session.as_ref() {
            content = content.child(div().font_semibold().child(session.info.name.clone()));
            for group in session.file_groups() {
                content = content.child(
                    div()
                        .mt_3()
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().muted_foreground)
                        .child(group.name),
                );
                for file in group.files {
                    let is_dirty = self
                        .shared
                        .documents
                        .borrow()
                        .get(file.id)
                        .is_some_and(|document| document.dirty);
                    let label = if is_dirty {
                        format!("{} *", file.label)
                    } else {
                        file.label
                    };
                    let id = file.id;
                    content = content.child(
                        Button::new(format!("project-file-{}", id.0))
                            .ghost()
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                *this.shared.active_file.borrow_mut() = Some(id);
                                let _ = this.shell.update(cx, |shell, cx| {
                                    shell.open_file(id, window, cx);
                                });
                            })),
                    );
                }
            }
            if !session.info.ip_cores.is_empty() {
                content = content.child(
                    div()
                        .mt_3()
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().muted_foreground)
                        .child("IP Cores"),
                );
                for core in &session.info.ip_cores {
                    content = content.child(div().pl_3().child(core.name.clone()));
                }
            }
        } else {
            content = content.child(
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child("Open or create a project"),
            );
        }
        div()
            .id("project-region")
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().tab_active)
            .child(content)
            .test_support()
    }
}
