mod editor;
mod job_workflows;
mod panels;
mod project_panel;
mod project_workflows;
mod shared;
mod shell;

pub(crate) use editor::{DocumentChanged, EditorPanel};
pub(crate) use panels::{OutputPanel, ProjectSummaryPanel};
pub(crate) use project_panel::ProjectPanel;
pub(crate) use shared::{SharedWorkspace, SplitOrientation};
#[cfg(test)]
pub(crate) use shell::WorkspaceShell;
pub(crate) use shell::run;
