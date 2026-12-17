mod actions;
mod alchitry_dialog;
mod dialogs;
mod dock_skin;
mod editor;
mod frame_rate;
mod job_workflows;
mod minimap;
mod new_file_dialog;
mod new_project_dialog;
mod panels;
mod project_panel;
mod project_workflows;
mod settings_window;
mod settings_workflows;
mod shared;
mod shell;
mod smooth_scroll;
mod symbol_hover;
mod toolbar;
mod tree_view;

#[cfg(test)]
pub(crate) use actions::{
    SplitEditorRight, ToggleBuildLogLineWrap, ToggleEditorLineWrap, register_keybindings,
};
pub(crate) use dock_skin::{AlchitryDockRenderer, sash_handle_appearance};
#[cfg(test)]
pub(crate) use editor::code_gutter_style;
pub(crate) use editor::{DocumentChanged, EditorTabPanel, EmptyEditorPanel};
pub(crate) use frame_rate::{FrameRateTracker, RenderTimeRecorder};
pub(crate) use panels::{OutputPanel, ProjectSummaryPanel};
pub(crate) use project_panel::ProjectPanel;
pub(crate) use shared::{BuildState, SharedWorkspace};
pub(crate) use shell::{WorkspaceShell, run};
#[cfg(test)]
pub(crate) use smooth_scroll::band_side_strips;
pub(crate) use smooth_scroll::{SmoothScrollArea, SmoothScrollEditor, SmoothScrollState};
