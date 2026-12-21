use alchitry_build::read_build_reports;
use gpui_kit::*;

use crate::{
    panels::simulation::SimulationModel, services::project::ProjectSession, workspace::BuildState,
};

use super::WorkspaceShell;

impl WorkspaceShell {
    pub(in crate::workspace) fn request_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.save_workspace_state(window, cx);
        self.pending_dialog = None;
        self.save_all_documents(cx);
        if !self.shared.documents.borrow().has_unsaved_changes() {
            return true;
        }
        self.with_unsaved_confirmation(
            "close the window".to_owned(),
            true,
            window,
            cx,
            |_, window, _| window.remove_window(),
        );
        false
    }

    pub(crate) fn set_session(
        &mut self,
        session: ProjectSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_session_with_initial(session, true, window, cx);
    }

    pub(crate) fn set_session_with_initial(
        &mut self,
        mut session: ProjectSession,
        open_initial_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared.session.borrow().is_some() {
            self.save_workspace_state(window, cx);
        }
        self.project_revision = self.project_revision.wrapping_add(1);
        self.pending_dialog = None;
        self.board_picker_open = false;
        self.backend_picker_open = false;
        self.load_status = None;
        self.load_animation_task = None;
        self.pending_load_after_build = None;
        let documents = std::mem::take(&mut session.documents);
        let initial_diagnostics = session.analysis.diagnostics();
        let active_file = if open_initial_file {
            session.info.files.first().map(|file| file.id)
        } else {
            None
        };
        #[cfg(not(test))]
        let generation = session.analysis.generation();
        #[cfg(test)]
        let generation = 0;
        #[cfg(not(test))]
        if session
            .info
            .files
            .iter()
            .any(|file| file.language == alchitry_project::Language::Python)
            && session.analysis.current_sequence() == 0
        {
            let _ = session.analysis.refresh_diagnostics();
        }
        #[cfg(not(test))]
        let analysis_events = session.analysis.take_events();
        #[cfg(test)]
        drop(session.analysis.take_events());
        *self.shared.documents.borrow_mut() = documents;
        *self.shared.active_file.borrow_mut() = active_file;
        *self.shared.diagnostics.borrow_mut() = initial_diagnostics;
        self.shared.generation.set(generation);
        let last_build = session.info.board.and_then(|board| {
            let project_directory = session
                .info
                .path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            let build_directory = project_directory.join("build");
            build_directory.is_dir().then(|| {
                let reports = read_build_reports(&build_directory, board, None);
                BuildState::Previous {
                    timing: reports.timing,
                    utilization: reports.utilization,
                }
            })
        });
        *self.shared.last_build.borrow_mut() = last_build;
        *self.shared.simulation.borrow_mut() = SimulationModel::default();
        let project_path = session.info.path.clone();
        *self.shared.session.borrow_mut() = Some(session);
        self.close_all_board_simulations(window, cx);
        self.reset_editor_tabs(window, cx);
        if open_initial_file {
            self.settings_store
                .set_last_project(Some(project_path.clone()));
            self.project_panel
                .update(cx, |panel, _| panel.reset_scroll());
        }
        let restored_layout = open_initial_file
            && self
                .settings_store
                .editor_layout(&project_path)
                .cloned()
                .is_some_and(|layout| self.restore_editor_layout(&layout, window, cx));
        if !restored_layout && let Some(file) = active_file {
            self.open_file(file, window, cx);
        }
        #[cfg(not(test))]
        if let Some(events) = analysis_events {
            let shell = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Ok(event) = events.recv().await {
                    let _ = shell.update(cx, |shell, cx| shell.handle_analysis_event(event, cx));
                }
            })
            .detach();
        }
    }
}
