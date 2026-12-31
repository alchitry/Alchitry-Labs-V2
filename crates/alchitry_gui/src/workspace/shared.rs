use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::Rc,
};

use crate::{
    panels::simulation::SimulationModel, services::document::DocumentStore,
    services::git::GitWorkspaceState, services::project::ProjectSession,
    services::settings::ScrollbarStyle,
};
use alchitry_build::{TimingPath, TimingSummary, UtilizationSummary};
use alchitry_diagnostics::{Diagnostic, FileId};
use alchitry_project::DesignHierarchy;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TimingHighlightEntry {
    pub(crate) lucid_file: String,
    pub(crate) offset: usize,
    pub(crate) end: Option<usize>,
    pub(crate) is_endpoint: bool,
    pub(crate) label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TimingEditorHighlight {
    pub(crate) path_index: usize,
    pub(crate) summary_label: String,
    pub(crate) is_failing: bool,
    pub(crate) slack_ns: Option<f64>,
    pub(crate) entries: Vec<TimingHighlightEntry>,
}

impl TimingEditorHighlight {
    pub(crate) fn from_path(path: &TimingPath) -> Self {
        let mut entries = Vec::new();
        let mut push_loc =
            |loc: &alchitry_build::ResolvedLucidLocation, is_endpoint: bool, label: String| {
                let Some(file) = loc.file.as_deref().filter(|f| !f.is_empty()) else {
                    return;
                };
                let Some(start) = loc.start else {
                    return;
                };
                let offset = start as usize;
                let end = loc.end.map(|end| end as usize).filter(|&end| end > offset);
                if !entries.iter().any(|e: &TimingHighlightEntry| {
                    e.lucid_file == file && e.offset == offset && e.is_endpoint == is_endpoint
                }) {
                    entries.push(TimingHighlightEntry {
                        lucid_file: file.to_owned(),
                        offset,
                        end,
                        is_endpoint,
                        label,
                    });
                }
            };
        if let Some(src) = &path.source_lucid {
            push_loc(src, true, format!("Source: {}", src.display));
        }
        if let Some(dst) = &path.destination_lucid {
            push_loc(dst, true, format!("Destination: {}", dst.display));
        }
        for hop in &path.hops {
            if let Some(loc) = &hop.lucid {
                push_loc(loc, false, format!("Hop: {}", loc.display));
            }
        }
        let slack_text = path
            .slack_ns
            .map(|s| format!("{s:+.3} ns"))
            .unwrap_or_else(|| "—".to_owned());
        let summary_label = format!(
            "Path #{} ({slack_text}): {} → {}",
            path.index,
            path.display_source(),
            path.display_destination(),
        );
        Self {
            path_index: path.index,
            summary_label,
            is_failing: path.is_failing(),
            slack_ns: path.slack_ns,
            entries,
        }
    }
}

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
    /// Monotonically incremented whenever `job_output` is mutated via `SharedWorkspace` helpers.
    pub(crate) job_output_revision: Rc<Cell<u64>>,
    /// Monotonically incremented whenever existing prefix lines in `job_output` are cleared,
    /// replaced, or drained from the front (invalidating append-only incremental sync).
    pub(crate) job_output_reset_revision: Rc<Cell<u64>>,
    pub(crate) last_build: Rc<RefCell<Option<BuildState>>>,
    pub(crate) timing_highlight: Rc<RefCell<Option<TimingEditorHighlight>>>,
    pub(crate) simulation: Rc<RefCell<SimulationModel>>,
    pub(crate) git: Rc<RefCell<GitWorkspaceState>>,
    pub(crate) editor_line_wrap: Rc<Cell<bool>>,
    pub(crate) build_log_line_wrap: Rc<Cell<bool>>,
    pub(crate) editor_scrollbar: Rc<Cell<ScrollbarStyle>>,
    pub(crate) build_log_scrollbar: Rc<Cell<ScrollbarStyle>>,
    pub(crate) sv_indent_spaces: Rc<Cell<usize>>,
    pub(crate) hardware_debugger_enabled: Rc<Cell<bool>>,
    pub(crate) debugger_probe_paths: Rc<RefCell<HashSet<String>>>,
}

impl SharedWorkspace {
    pub(crate) fn clear_job_output(&self) {
        self.job_output.borrow_mut().clear();
        self.job_output_revision
            .set(self.job_output_revision.get().wrapping_add(1));
        self.job_output_reset_revision
            .set(self.job_output_reset_revision.get().wrapping_add(1));
    }

    pub(crate) fn append_job_output(&self, output: &str, max_lines: usize) {
        let mut lines = self.job_output.borrow_mut();
        let prev_len = lines.len();
        lines.extend(output.lines().map(str::to_owned));
        let mut drained = false;
        if lines.len() > max_lines {
            let excess = lines.len() - max_lines;
            lines.drain(0..excess);
            drained = true;
        }
        if lines.len() != prev_len || drained {
            self.job_output_revision
                .set(self.job_output_revision.get().wrapping_add(1));
            if drained {
                self.job_output_reset_revision
                    .set(self.job_output_reset_revision.get().wrapping_add(1));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn replace_job_output(&self, next: Vec<String>) {
        *self.job_output.borrow_mut() = next;
        self.job_output_revision
            .set(self.job_output_revision.get().wrapping_add(1));
        self.job_output_reset_revision
            .set(self.job_output_reset_revision.get().wrapping_add(1));
    }

    #[cfg(test)]
    pub(crate) fn push_job_output_lines(&self, extra: impl IntoIterator<Item = String>) {
        let mut lines = self.job_output.borrow_mut();
        let prev_len = lines.len();
        lines.extend(extra);
        if lines.len() != prev_len {
            self.job_output_revision
                .set(self.job_output_revision.get().wrapping_add(1));
        }
    }
}
