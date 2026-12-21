pub(crate) mod editor;
pub(crate) mod output;
pub(crate) mod project;
pub(crate) mod project_summary;
pub(crate) mod serial_terminal;

#[cfg(test)]
pub(crate) use editor::code_gutter_style;
pub(crate) use editor::{DocumentChanged, DocumentFocusLost, EditorTabPanel, EmptyEditorPanel};
pub(crate) use output::OutputPanel;
pub(crate) use project::ProjectPanel;
#[cfg(test)]
pub(crate) use project::SyncIpCores;
pub(crate) use project_summary::ProjectSummaryPanel;
pub(crate) use serial_terminal::SerialTerminalPanel;
