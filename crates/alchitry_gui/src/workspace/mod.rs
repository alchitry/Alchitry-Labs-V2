mod dock_skin;
mod editor;
mod job_workflows;
mod panels;
mod project_panel;
mod project_workflows;
mod settings_workflows;
mod shared;
mod shell;
mod smooth_scroll;

pub(crate) use dock_skin::AlchitryDockRenderer;
pub(crate) use editor::{DocumentChanged, EditorTabPanel, EmptyEditorPanel};
pub(crate) use panels::{OutputPanel, ProjectSummaryPanel};
pub(crate) use project_panel::ProjectPanel;
pub(crate) use shared::{SharedWorkspace, SplitOrientation};
pub(crate) use shell::WorkspaceShell;
#[cfg(test)]
pub(crate) use shell::register_keybindings;
pub(crate) use shell::run;
pub(crate) use smooth_scroll::{SmoothScrollArea, SmoothScrollEditor, SmoothScrollState};
