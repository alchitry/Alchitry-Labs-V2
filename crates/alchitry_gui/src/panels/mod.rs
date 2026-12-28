pub(crate) mod board_simulation;
pub(crate) mod debugger;
pub(crate) mod editor;
pub(crate) mod git;
pub(crate) mod output;
pub(crate) mod pin_planner;
pub(crate) mod project;
pub(crate) mod project_search;
pub(crate) mod project_summary;
pub(crate) mod register_interface;
pub(crate) mod serial_terminal;
pub(crate) mod simulation;
pub(crate) mod sv_preview;
pub(crate) mod timing;
pub(crate) mod welcome;

pub(crate) use board_simulation::BoardSimulationPanel;
#[allow(unused_imports)]
pub(crate) use debugger::HardwareDebuggerPanel;
pub(crate) use editor::{
    DocumentChanged, DocumentFocusLost, EditorTabPanel, code_editor_style, code_gutter_style,
};
pub(crate) use git::GitPanel;
pub(crate) use output::OutputPanel;
pub(crate) use pin_planner::PinPlannerPanel;
pub(crate) use project::ProjectPanel;
#[cfg(test)]
pub(crate) use project::SyncIpCores;
pub(crate) use project_search::ProjectSearchPanel;
pub(crate) use project_summary::ProjectSummaryPanel;
pub(crate) use register_interface::RegisterInterfacePanel;
pub(crate) use serial_terminal::SerialTerminalPanel;
pub(crate) use simulation::SimulationPanel;
pub(crate) use sv_preview::SvPreviewPanel;
pub(crate) use timing::TimingPanel;
pub(crate) use welcome::EmptyEditorPanel;
