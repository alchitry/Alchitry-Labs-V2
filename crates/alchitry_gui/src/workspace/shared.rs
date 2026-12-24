use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use crate::{
    panels::simulation::SimulationModel, services::document::DocumentStore,
    services::git::GitWorkspaceState, services::project::ProjectSession,
    services::settings::ScrollbarStyle,
};
use alchitry_build::{TimingSummary, UtilizationSummary};
use alchitry_diagnostics::{Diagnostic, FileId};
use alchitry_project::DesignHierarchy;

#[derive(Clone, Debug)]
pub(crate) enum BuildState {
    Running,
    Succeeded {
        timing: Option<TimingSummary>,
        utilization: Option<UtilizationSummary>,
    },
    Previous {
        timing: Option<TimingSummary>,
        utilization: Option<UtilizationSummary>,
    },
    Failed(String),
    Cancelled,
}

#[derive(Clone)]
pub(crate) struct SharedWorkspace {
    pub(crate) session: Rc<RefCell<Option<ProjectSession>>>,
    pub(crate) documents: Rc<RefCell<DocumentStore>>,
    pub(crate) active_file: Rc<RefCell<Option<FileId>>>,
    pub(crate) generation: Rc<Cell<u64>>,
    pub(crate) diagnostics: Rc<RefCell<Vec<Diagnostic>>>,
    pub(crate) hierarchy: Rc<RefCell<DesignHierarchy>>,
    pub(crate) hierarchy_revision: Rc<Cell<u64>>,
    pub(crate) status: Rc<RefCell<String>>,
    pub(crate) job_output: Rc<RefCell<Vec<String>>>,
    pub(crate) last_build: Rc<RefCell<Option<BuildState>>>,
    pub(crate) simulation: Rc<RefCell<SimulationModel>>,
    pub(crate) git: Rc<RefCell<GitWorkspaceState>>,
    pub(crate) editor_line_wrap: Rc<Cell<bool>>,
    pub(crate) build_log_line_wrap: Rc<Cell<bool>>,
    pub(crate) editor_scrollbar: Rc<Cell<ScrollbarStyle>>,
    pub(crate) build_log_scrollbar: Rc<Cell<ScrollbarStyle>>,
}
