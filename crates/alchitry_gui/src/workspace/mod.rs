mod actions;
mod alchitry_dialog;
mod board_workflows;
mod component_library_window;
mod confirmation_dialog;
mod dialogs;
mod dock_skin;
mod editor;
mod editor_chrome;
mod frame_rate;
mod ip_workflows;
mod job_workflows;
mod minimap;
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
mod smooth_scroll;
mod symbol_hover;
mod toolbar;
mod tree_view;

#[cfg(test)]
pub(crate) use actions::{
    SplitEditorRight, ToggleBuildLogLineWrap, ToggleEditorLineWrap, register_keybindings,
};
pub(crate) use component_library_window::warm_component_catalog;
pub(crate) use dock_skin::{AlchitryDockRenderer, sash_handle_appearance};
#[cfg(test)]
pub(crate) use editor::code_gutter_style;
pub(crate) use editor::{DocumentChanged, DocumentFocusLost, EditorTabPanel, EmptyEditorPanel};
pub(crate) use editor_chrome::EditorChrome;
#[cfg(test)]
pub(crate) use editor_chrome::band_side_strips;
pub(crate) use frame_rate::{FrameRateTracker, RenderTimeRecorder};
pub(crate) use panels::{OutputPanel, ProjectSummaryPanel};
pub(crate) use project_panel::ProjectPanel;
pub(crate) use serial_terminal::SerialTerminalPanel;
pub(crate) use shared::{BuildState, SharedWorkspace};
pub(crate) use shell::{WorkspaceShell, run};
pub(crate) use shortcuts::validate_shortcut_string;
pub(crate) use smooth_scroll::{
    SmoothEditorScroll, SmoothScrollEditor, SmoothScrollExt, SmoothScrollHandle,
};
