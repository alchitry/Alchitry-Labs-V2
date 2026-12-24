use std::{collections::BTreeSet, time::Duration};

use alchitry_diagnostics::FileId;
use gpui_kit::*;

use crate::ui::ConfirmationPrompt;

use super::WorkspaceShell;

const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);
const RELOAD_FROM_DISK: &str = "Reload from Disk";
const KEEP_EDITOR_CHANGES: &str = "Keep Editor Changes";

impl WorkspaceShell {
    pub(crate) fn sync_document_views(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            if entry.panel.read(cx).file == file {
                entry.panel.update(cx, |panel, cx| {
                    panel.synchronize_view(window, cx);
                    panel.notify_tab_group(cx);
                });
            }
        }
        self.notify_sv_previews_document_changed(file, window, cx);
    }

    pub(in crate::workspace) fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all_documents(cx);
        self.check_external_changes(window, cx);
    }

    pub(in crate::workspace) fn save_all_documents(&mut self, cx: &mut Context<Self>) {
        match self.shared.documents.borrow_mut().save_all() {
            Ok(saved) => {
                *self.shared.status.borrow_mut() = if saved == 0 {
                    "All files are saved.".to_owned()
                } else {
                    format!("Saved {saved} file(s).")
                };
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
            }
        }
        self.refresh_git_status(cx);
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn schedule_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.autosave_task.take();
        self.autosave_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_DELAY).await;
            let _ = this.update_in(cx, |shell, window, cx| shell.autosave(window, cx));
        }));
    }

    fn autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.shared.documents.borrow_mut().save_all() {
            *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
        }
        self.refresh_git_status(cx);
        self.notify_panels(cx);
        cx.notify();
        self.check_external_changes(window, cx);
    }

    pub(super) fn focus_lost(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.shared.documents.borrow_mut().save(file) {
            *self.shared.status.borrow_mut() = format!("Could not save file: {error}");
        }
        self.refresh_git_status(cx);
        self.notify_panels(cx);
        cx.notify();
        self.check_external_changes(window, cx);
    }

    pub(super) fn observe_window_activation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.is_window_active() {
            self.check_external_changes(window, cx);
            self.refresh_git_status(cx);
        } else {
            self.autosave(window, cx);
        }
    }

    pub(crate) fn check_external_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.external_tool_running {
            return;
        }
        self.prune_closed_editor_panels(cx);
        let open_files = self
            .editor_panels
            .iter()
            .map(|entry| entry.panel.read(cx).file)
            .collect::<BTreeSet<_>>();
        let (open_ids, open_paths, closed_ids) = {
            let documents = self.shared.documents.borrow();
            let mut open_ids = Vec::new();
            let mut open_paths = Vec::new();
            let mut closed_ids = Vec::new();
            for id in documents.external_changes() {
                if open_files.contains(&id) {
                    if let Some(document) = documents.get(id) {
                        open_ids.push(id);
                        open_paths.push(document.path.clone());
                    }
                } else {
                    closed_ids.push(id);
                }
            }
            (open_ids, open_paths, closed_ids)
        };
        if !closed_ids.is_empty() {
            self.resolve_external_changes(&closed_ids, true, window, cx);
        }
        if open_ids.is_empty()
            || !window.is_window_active()
            || self.pending_dialog.is_some()
            || self.dialog_modal_blocked()
        {
            return;
        }
        let project_revision = self.project_revision;
        let message = format!(
            "The following files changed outside the editor:\n\n{}\n\nReload from disk or keep your editor changes?",
            open_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        self.open_confirmation_dialog(
            "File changed on disk",
            ConfirmationPrompt::new(message, KEEP_EDITOR_CHANGES, RELOAD_FROM_DISK)
                .dismiss_as_confirm(),
            window,
            cx,
            move |shell, keep_changes, window, cx| {
                if shell.project_revision == project_revision {
                    shell.resolve_external_changes(&open_ids, !keep_changes, window, cx);
                }
            },
        );
    }

    pub(crate) fn resolve_external_changes(
        &mut self,
        ids: &[FileId],
        reload: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut resolved = 0;
        for id in ids {
            let result = if reload {
                self.shared.documents.borrow_mut().reload_from_disk(*id)
            } else {
                self.shared
                    .documents
                    .borrow_mut()
                    .overwrite_disk(*id)
                    .map(|()| true)
            };
            match result {
                Ok(true) => {
                    resolved += 1;
                    if reload {
                        if let Some(document) = self.shared.documents.borrow().get(*id).cloned()
                            && let Some(session) = self.shared.session.borrow_mut().as_mut()
                        {
                            let _ = session.analysis.update_document(
                                document.id,
                                document.path.clone(),
                                document.text,
                                document.role,
                                document.revision,
                            );
                        }
                        self.sync_document_views(*id, window, cx);
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    *self.shared.status.borrow_mut() =
                        format!("Could not resolve file change: {error}");
                }
            }
        }
        if resolved > 0 {
            if reload {
                *self.shared.status.borrow_mut() =
                    format!("Reloaded {resolved} file(s) from disk.");
            } else {
                *self.shared.status.borrow_mut() =
                    format!("Kept editor changes for {resolved} file(s).");
            }
        }
        self.notify_panels(cx);
        cx.notify();
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn handle_analysis_event(
        &mut self,
        event: crate::services::analysis::AnalysisEvent,
        cx: &mut Context<Self>,
    ) {
        if self.shared.generation.get() != event.generation {
            return;
        }
        let diagnostic_count = event.diagnostics.len();
        let accepted = {
            let mut session = self.shared.session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            if session.analysis.current_sequence() != event.sequence {
                return;
            }
            session.diagnostic_count = diagnostic_count;
            true
        };
        if !accepted {
            return;
        }
        *self.shared.diagnostics.borrow_mut() = event.diagnostics.clone();
        *self.shared.hierarchy.borrow_mut() = event.hierarchy;
        self.shared
            .hierarchy_revision
            .set(self.shared.hierarchy_revision.get().wrapping_add(1));
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry.panel.update(cx, |panel, cx| {
                panel.apply_diagnostics(&event.diagnostics, cx);
            });
        }
        for panel in &self.sv_preview_panels {
            panel.update(cx, |panel, cx| {
                panel.on_analysis_updated(cx);
            });
        }
        *self.shared.status.borrow_mut() = if let Some(error) = event.error {
            format!("Analysis failed: {error}")
        } else {
            format!("Analysis complete · {diagnostic_count} diagnostics")
        };
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn format_active_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.active_editor_panel(window, cx) else {
            *self.shared.status.borrow_mut() = "Open a file before formatting.".to_owned();
            cx.notify();
            return;
        };
        panel.update(cx, |panel, cx| panel.format_document(window, cx));
    }

    pub(crate) fn show_code_actions_in_active_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.active_editor_panel(window, cx) else {
            return;
        };
        panel.update(cx, |panel, cx| panel.open_code_actions(window, cx));
    }

    pub(crate) fn rename_symbol_in_active_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.active_editor_panel(window, cx) else {
            return;
        };
        panel.update(cx, |panel, cx| panel.open_rename_symbol(window, cx));
    }
}
