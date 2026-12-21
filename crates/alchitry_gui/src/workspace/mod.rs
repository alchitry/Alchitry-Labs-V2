mod actions;
mod board_workflows;
mod component_library_window;
mod dialogs;
mod editor;
mod ip_workflows;
mod job_workflows;
pub(crate) mod load_status;
mod new_file_dialog;
mod new_project_dialog;
mod panels;
mod project_panel;
mod project_workflows;
mod serial_terminal;
mod settings_window;
mod settings_workflows;
mod shared;
mod shell;
mod shortcuts;
mod status_bar;
mod symbol_hover;
mod toolbar;

#[cfg(test)]
pub(crate) use actions::{
    SplitEditorRight, ToggleBuildLogLineWrap, ToggleEditorLineWrap, register_keybindings,
};
pub(crate) use component_library_window::warm_component_catalog;
#[cfg(test)]
pub(crate) use editor::code_gutter_style;
pub(crate) use editor::{DocumentChanged, DocumentFocusLost, EditorTabPanel, EmptyEditorPanel};
pub(crate) use panels::{OutputPanel, ProjectSummaryPanel};
pub(crate) use project_panel::ProjectPanel;
#[cfg(test)]
pub(crate) use project_panel::SyncIpCores;
pub(crate) use serial_terminal::SerialTerminalPanel;
pub(crate) use shared::{BuildState, SharedWorkspace};
pub(crate) use shell::{WorkspaceShell, run};
pub(crate) use shortcuts::validate_shortcut_string;
