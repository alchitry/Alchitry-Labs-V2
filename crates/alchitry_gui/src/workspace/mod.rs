pub(crate) mod actions;
pub(crate) mod load_status;
mod shared;
mod shell;
pub(crate) mod shortcuts;
mod status_bar;
mod toolbar;
pub(crate) mod workflows;

#[cfg(test)]
pub(crate) use actions::{
    SplitEditorRight, ToggleBuildLogLineWrap, ToggleEditorLineWrap, register_keybindings,
};
pub(crate) use shared::{BuildState, SharedWorkspace};
pub(crate) use shell::{WorkspaceShell, run};
pub(crate) use shortcuts::validate_shortcut_string;
#[cfg(test)]
pub(crate) use status_bar::board_option_hover_colors;
