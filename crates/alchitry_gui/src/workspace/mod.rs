pub(crate) mod actions;
pub(crate) mod command_palette;
pub(crate) mod load_status;
pub(crate) mod navigation;
mod shared;
mod shell;
pub(crate) mod shortcuts;
mod status_bar;
pub(crate) mod toolbar;
pub(crate) mod workflows;

#[cfg(test)]
pub(crate) use actions::{
    SplitEditorRight, ToggleBuildLogLineWrap, ToggleEditorLineWrap, register_keybindings,
};
pub(crate) use shared::{BuildState, SharedWorkspace, TimingEditorHighlight};
pub(crate) use shell::{LaunchConfig, WorkspaceShell, open_labs_window, run, saved_window_bounds};
pub(crate) use shortcuts::validate_shortcut_string;
