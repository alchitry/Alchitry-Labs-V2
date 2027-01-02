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
        let loaded_debug_cfg = alchitry_project::DebugConfig::load_sidecar(&session.info.path);
        let dbg_enabled = loaded_debug_cfg.as_ref().is_some_and(|cfg| cfg.enabled);
        let dbg_probes = loaded_debug_cfg
            .as_ref()
            .map(crate::panels::debugger::collect_debug_probe_paths)
            .unwrap_or_default();
        self.shared.hardware_debugger_enabled.set(dbg_enabled);
        *self.shared.debugger_probe_paths.borrow_mut() = dbg_probes;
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
                        let has_sv =
                            session.info.files.iter().any(|file| {
                                file.language == alchitry_project::Language::SystemVerilog
                            });
                        let live_name_map =
                            alchitry_build::build_name_map_needs_refresh(&build_directory, has_sv)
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
                    for panel in &shell.hardware_debuggers {
                        panel.update(cx, |_, cx| cx.notify());
                    }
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

    fn load_debug_config_for_edit(
        &self,
        alp_path: &std::path::Path,
        cx: &App,
    ) -> Result<alchitry_project::DebugConfig, String> {
        if let Some(panel) = self.hardware_debuggers.first() {
            let panel = panel.read(cx);
            if panel.config_error().is_none() {
                return Ok(panel.config.clone());
            }
        }
        alchitry_project::DebugConfig::try_load_sidecar(alp_path).map(|opt| opt.unwrap_or_default())
    }

    fn persist_and_sync_debug_config(
        &mut self,
        alp_path: &std::path::Path,
        mut config: alchitry_project::DebugConfig,
        status_message: String,
        cx: &mut Context<Self>,
    ) {
        for domain in &mut config.domains {
            domain.clock_freq_hz = None;
        }
        if let Err(err) = config.save_sidecar(alp_path) {
            *self.shared.status.borrow_mut() = format!("Failed to save debug.json: {err}");
            cx.notify();
            return;
        }
        self.shared.hardware_debugger_enabled.set(config.enabled);
        *self.shared.debugger_probe_paths.borrow_mut() =
            crate::panels::debugger::collect_debug_probe_paths(&config);
        for panel in self.hardware_debuggers.clone() {
            let cfg = config.clone();
            panel.update(cx, |panel, cx| {
                panel.sync_external_debug_config(cfg, cx);
            });
        }
        *self.shared.status.borrow_mut() = status_message;
        cx.notify();
    }

    pub(crate) fn add_debugger_probe_signals(
        &mut self,
        paths: &[SharedString],
        cx: &mut Context<Self>,
    ) {
        if paths.iter().all(|path| path.trim().is_empty()) {
            return;
        }
        let Some(alp_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return;
        };
        let mut config = match self.load_debug_config_for_edit(&alp_path, cx) {
            Ok(cfg) => cfg,
            Err(err) => {
                *self.shared.status.borrow_mut() = format!("Failed to load debug.json: {err}");
                cx.notify();
                return;
            }
        };
        if config.domains.is_empty() {
            let clock = {
                let hierarchy = self.shared.hierarchy.borrow();
                let documents = self.shared.documents.borrow();
                crate::panels::debugger::default_clock_signal_for_project(&hierarchy, &documents)
            };
            config.domains.push(alchitry_project::DebugProbeDomain {
                clock,
                reset: None,
                clock_freq_hz: None,
                signals: Vec::new(),
            });
        } else if config.domains[0].clock.trim().is_empty() {
            let hierarchy = self.shared.hierarchy.borrow();
            let documents = self.shared.documents.borrow();
            config.domains[0].clock =
                crate::panels::debugger::default_clock_signal_for_project(&hierarchy, &documents);
        }
        let mut existing = crate::panels::debugger::collect_debug_probe_paths(&config);
        let domain = &mut config.domains[0];
        let mut added_count = 0usize;
        let mut first_added: Option<String> = None;
        for raw_path in paths {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() || !existing.insert(trimmed.to_owned()) {
                continue;
            }
            domain.signals.push(alchitry_project::DebugProbeSignal {
                path: trimmed.to_owned(),
                width: None,
                radix: None,
                triggerable: true,
            });
            if first_added.is_none() {
                first_added = Some(trimmed.to_owned());
            }
            added_count += 1;
        }
        if added_count == 0 && config.enabled {
            *self.shared.debugger_probe_paths.borrow_mut() = existing;
            *self.shared.status.borrow_mut() = if paths.len() == 1 {
                format!("{} is already in Hardware Debugger.", paths[0])
            } else {
                "All selected signals are already in Hardware Debugger.".to_owned()
            };
            cx.notify();
            return;
        }
        config.enabled = true;
        let status = match (added_count, first_added) {
            (1, Some(path)) => format!("Added {path} to Hardware Debugger."),
            (n, _) if n > 1 => format!("Added {n} signals to Hardware Debugger."),
            _ => "Enabled Hardware Debugger.".to_owned(),
        };
        self.persist_and_sync_debug_config(&alp_path, config, status, cx);
    }

    pub(crate) fn remove_debugger_probe_signals(
        &mut self,
        paths: &[SharedString],
        cx: &mut Context<Self>,
    ) {
        let Some(alp_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return;
        };
        let mut config = match self.load_debug_config_for_edit(&alp_path, cx) {
            Ok(cfg) => cfg,
            Err(err) => {
                *self.shared.status.borrow_mut() = format!("Failed to load debug.json: {err}");
                cx.notify();
                return;
            }
        };
        let to_remove: std::collections::HashSet<&str> = paths
            .iter()
            .map(|path| path.trim())
            .filter(|path| !path.is_empty())
            .collect();
        if to_remove.is_empty() {
            return;
        }
        let mut removed_count = 0usize;
        let mut first_removed: Option<String> = None;
        for domain in &mut config.domains {
            domain.signals.retain(|sig| {
                if to_remove.contains(sig.path.as_str()) {
                    if first_removed.is_none() {
                        first_removed = Some(sig.path.clone());
                    }
                    removed_count += 1;
                    false
                } else {
                    true
                }
            });
        }
        if removed_count == 0 {
            *self.shared.debugger_probe_paths.borrow_mut() =
                crate::panels::debugger::collect_debug_probe_paths(&config);
            cx.notify();
            return;
        }
        let status = match (removed_count, first_removed) {
            (1, Some(path)) => format!("Removed {path} from Hardware Debugger."),
            (n, _) => format!("Removed {n} signals from Hardware Debugger."),
        };
        self.persist_and_sync_debug_config(&alp_path, config, status, cx);
    }
}
