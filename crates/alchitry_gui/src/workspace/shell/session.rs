use gpui_kit::*;

use crate::{
    panels::simulation::SimulationModel,
    services::{project::ProjectSession, settings::load_project_workspace},
    workspace::BuildState,
};

use super::WorkspaceShell;

impl WorkspaceShell {
    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.save_workspace_state(window, cx);
        self.pending_dialog = None;
        self.prepare_close_documents(window, cx);
        if !self.has_unresolved_close_documents(cx) {
            return true;
        }
        self.with_close_changes_resolved(
            "close the window".to_owned(),
            window,
            cx,
            |shell, window, cx| {
                shell.save_workspace_state(window, cx);
                window.remove_window();
            },
        );
        false
    }

    pub(in crate::workspace) fn switch_to_loader(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switching_window_mode {
            return;
        }
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Finish or cancel the active job before switching to Alchitry Loader.".to_owned();
            cx.notify();
            return;
        }
        self.save_workspace_state(window, cx);
        self.with_unsaved_confirmation(
            "switch to Alchitry Loader".to_owned(),
            true,
            window,
            cx,
            |shell, window, cx| {
                if shell.switching_window_mode {
                    return;
                }
                shell.switching_window_mode = true;
                shell.save_workspace_state(window, cx);
                let previous_mode = shell.settings_store.settings().window_mode;
                shell
                    .settings_store
                    .set_window_mode(crate::services::settings::AppWindowMode::Loader);
                let settings = shell.settings_store.settings().clone();
                let open_task = crate::windows::open_loader_window(&settings, None, cx);
                let current_window = window.window_handle();
                cx.spawn(async move |this, cx| match open_task.await {
                    Ok((loader_window, _)) => {
                        let _ = this.update(cx, |shell, cx| {
                            if let Some(dialog_window) = shell.dialog_window.take() {
                                let _ =
                                    dialog_window.update(cx, |_, dialog, _| dialog.remove_window());
                            }
                        });
                        let _ = current_window.update(cx, |_, window, _| window.remove_window());
                        let _ = loader_window.update(cx, |_, window, _| window.activate_window());
                    }
                    Err(error) => {
                        let _ = this.update(cx, |shell, cx| {
                            shell.switching_window_mode = false;
                            shell.settings_store.set_window_mode(previous_mode);
                            *shell.shared.status.borrow_mut() =
                                format!("Could not open Alchitry Loader: {error}");
                            cx.notify();
                        });
                    }
                })
                .detach();
            },
        );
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
        session: ProjectSession,
        open_initial_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_session_with_preloaded_build(session, open_initial_file, None, window, cx);
    }

    pub(crate) fn set_session_with_preloaded_build(
        &mut self,
        mut session: ProjectSession,
        open_initial_file: bool,
        preloaded_build: Option<Option<BuildState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_project_root = self.current_project_root();
        if previous_project_root.is_some() {
            self.save_workspace_state(window, cx);
        }
        self.project_revision = self.project_revision.wrapping_add(1);
        self.project_open_id = self.project_open_id.wrapping_add(1);
        let project_revision = self.project_revision;
        self.pending_dialog = None;
        self.dismiss_references_overlay();
        self.navigation_history.clear();
        self.board_picker_open = false;
        self.backend_picker_open = false;
        self.load_status = None;
        self.load_animation_task = None;
        self.pending_load_after_build = None;
        let documents = std::mem::take(&mut session.documents);
        let initial_diagnostics = session.analysis.diagnostics();
        let initial_hierarchy = session.analysis.hierarchy();
        let active_file = if open_initial_file {
            session.info.files.first().map(|file| file.id)
        } else {
            None
        };
        session.analysis.start_on_executor(cx.background_executor());
        #[cfg(not(test))]
        let generation = session.analysis.generation();
        #[cfg(test)]
        let generation = 0;
        #[cfg(not(test))]
        if session.diagnostics_pending {
            session.diagnostics_pending = false;
            let _ = session
                .analysis
                .refresh_initial(Some(Box::new(alchitry_python::TyChecker::new())));
        } else if session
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
        *self.shared.hierarchy.borrow_mut() = initial_hierarchy;
        self.shared
            .hierarchy_revision
            .set(self.shared.hierarchy_revision.get().wrapping_add(1));
        self.shared.generation.set(generation);
        let dbg_enabled = alchitry_project::DebugConfig::load_sidecar(&session.info.path)
            .is_some_and(|cfg| cfg.enabled);
        self.shared.hardware_debugger_enabled.set(dbg_enabled);
        let async_build_lookup = match preloaded_build {
            Some(last_build) => {
                *self.shared.last_build.borrow_mut() = last_build;
                None
            }
            None => {
                let candidate = session.info.board.and_then(|board| {
                    let project_directory = session
                        .info
                        .path
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new("."));
                    let build_directory = project_directory.join("build");
                    build_directory.is_dir().then(|| {
                        let live_name_map =
                            alchitry_build::build_name_map_needs_shapes(&build_directory)
                                .then(|| session.analysis.pending_name_map())
                                .flatten();
                        (build_directory, board, live_name_map)
                    })
                });
                #[cfg(test)]
                {
                    let last_build = candidate.map(|(build_directory, board, live_name_map)| {
                        let reports = alchitry_build::read_build_reports_with_live_name_map(
                            &build_directory,
                            board,
                            None,
                            live_name_map.as_ref(),
                        );
                        BuildState::Previous {
                            timing: reports.timing,
                            utilization: reports.utilization,
                        }
                    });
                    *self.shared.last_build.borrow_mut() = last_build;
                    None::<(
                        std::path::PathBuf,
                        alchitry_boards::Board,
                        Option<alchitry_build::NameMap>,
                    )>
                }
                #[cfg(not(test))]
                {
                    *self.shared.last_build.borrow_mut() = None;
                    candidate
                }
            }
        };
        #[cfg(not(test))]
        if let Some((build_directory, board, live_name_map)) = async_build_lookup {
            let shell = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let reports = cx
                    .background_executor()
                    .spawn(async move {
                        alchitry_build::read_build_reports_with_live_name_map(
                            &build_directory,
                            board,
                            None,
                            live_name_map.as_ref(),
                        )
                    })
                    .await;
                let _ = shell.update(cx, |shell, cx| {
                    if shell.project_revision != project_revision
                        || shell.shared.last_build.borrow().is_some()
                    {
                        return;
                    }
                    *shell.shared.last_build.borrow_mut() = Some(BuildState::Previous {
                        timing: reports.timing,
                        utilization: reports.utilization,
                    });
                    shell.summary_panel.update(cx, |_, cx| cx.notify());
                    cx.notify();
                });
            })
            .detach();
        }
        #[cfg(test)]
        let _ = (async_build_lookup, project_revision);
        *self.shared.simulation.borrow_mut() = SimulationModel::default();
        let project_path = session.info.path.clone();
        let project_name = session.info.name.clone();
        let project_board = session.info.board.map(|board| board.name().to_owned());
        self.project_file_fingerprint =
            crate::services::file_watcher::DiskFingerprint::from_path(&project_path)
                .ok()
                .map(|(_, fingerprint)| fingerprint);
        self.project_file_deleted_warned = false;
        self.dismissed_external_hashes.clear();
        let project_root = project_path.parent().map(std::path::Path::to_path_buf);
        *self.shared.session.borrow_mut() = Some(session);
        let loaded_workspace = project_root
            .as_deref()
            .and_then(|root| load_project_workspace(root).ok().flatten())
            .unwrap_or_default();
        if open_initial_file || previous_project_root != project_root {
            self.apply_workspace_layout(loaded_workspace.layout, cx);
        }
        self.close_all_board_simulations(window, cx);
        self.close_all_sv_previews(window, cx);
        self.reset_editor_tabs(window, cx);
        self.command_palette
            .update(cx, |palette, cx| palette.close(false, window, cx));
        self.search_panel
            .update(cx, |panel, cx| panel.on_project_changed(cx));
        if open_initial_file {
            self.settings_store
                .set_last_project(Some(project_path.clone()));
            self.settings_store.record_recent_project(
                project_path.clone(),
                project_name,
                project_board,
            );
            self.project_panel
                .update(cx, |panel, _| panel.reset_for_project());
        } else {
            self.settings_store.update_recent_project_metadata(
                &project_path,
                project_name,
                project_board,
            );
        }
        let restored_layout = open_initial_file
            && loaded_workspace
                .editor_layout
                .as_ref()
                .is_some_and(|layout| self.restore_editor_layout(layout, window, cx));
        if !restored_layout && let Some(file) = active_file {
            self.open_file(file, window, cx);
        }
        self.refresh_git_status(cx);
        for panel in self.register_interfaces.clone() {
            panel.update(cx, |panel, cx| {
                panel.reload_for_current_project(window, cx);
            });
        }
        for panel in self.hardware_debuggers.clone() {
            panel.update(cx, |panel, cx| {
                panel.reload_for_current_project(window, cx);
            });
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

    pub(crate) fn set_hardware_debugger_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.shared.hardware_debugger_enabled.set(enabled);
        cx.notify();
    }
}
