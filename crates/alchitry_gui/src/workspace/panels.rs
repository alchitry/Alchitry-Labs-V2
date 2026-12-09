use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelEvent},
    },
    *,
};

use super::SharedWorkspace;

pub(crate) struct ProjectSummaryPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
}

impl EventEmitter<PanelEvent> for ProjectSummaryPanel {}

impl Focusable for ProjectSummaryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectSummaryPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectSummaryPanel"
    }
}

impl Panel for ProjectSummaryPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project Summary"
    }
}

impl Render for ProjectSummaryPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Open or create a project to see its summary.");
        };
        let board = session
            .info
            .board
            .map(|board| board.name())
            .unwrap_or("Unknown");
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child(session.info.name.clone()),
            )
            .child(format!("Board: {board}"))
            .child(format!(
                "Top module: {}",
                session.info.top.as_deref().unwrap_or("Not selected")
            ))
            .child(format!("{} project files", session.info.files.len()))
            .child(format!("{} live diagnostics", session.diagnostic_count))
    }
}

pub(crate) struct OutputPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
}

impl EventEmitter<PanelEvent> for OutputPanel {}

impl Focusable for OutputPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for OutputPanel {
    fn panel_name(&self) -> &'static str {
        "OutputPanel"
    }
}

impl Panel for OutputPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Output"
    }
}

impl Render for OutputPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut content = div()
            .flex()
            .flex_col()
            .gap_1()
            .size_full()
            .p_3()
            .text_sm()
            .child(self.shared.status.borrow().clone());
        if let Some(session) = self.shared.session.borrow().as_ref() {
            for diagnostic in session.analysis.diagnostics() {
                content = content.child(
                    div()
                        .text_color(match diagnostic.severity {
                            alchitry_diagnostics::Severity::Error => cx.theme().danger,
                            alchitry_diagnostics::Severity::Warning => cx.theme().warning,
                            alchitry_diagnostics::Severity::Info => cx.theme().info,
                        })
                        .child(format!(
                            "{}: {}",
                            diagnostic.severity.as_str(),
                            diagnostic.message
                        )),
                );
            }
        }
        for line in self.shared.job_output.borrow().iter() {
            content = content.child(div().child(line.clone()));
        }
        div()
            .id("output-region")
            .size_full()
            .child(content)
            .test_support()
    }
}
