use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    time::Duration,
};

use alchitry_diagnostics::FileId;
use gpui_kit::*;

use crate::{
    services::{
        document::{DocumentDiskSnapshot, ExternalFileState},
        file_watcher::{DiskProbe, probe_file},
    },
    ui::ConfirmationPrompt,
};

use super::WorkspaceShell;

const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);
const RELOAD_FROM_DISK: &str = "Reload from Disk";
const KEEP_EDITOR_CHANGES: &str = "Keep Editor Changes";

impl WorkspaceShell {
    pub(super) fn sync_document_views(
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
    }

    pub(crate) fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all_documents(cx);
        self.check_external_file_changes(window, cx);
    }

    pub(in crate::workspace) fn save_all_documents(&mut self, cx: &mut Context<Self>) {
        let result = self.shared.documents.borrow_mut().save_all();
        match result {
            Ok(saved) => {
                *self.shared.status.borrow_mut() = if saved == 0 {
                    if self.shared.documents.borrow().has_unsaved_changes() {
                        "Some unsaved files have external disk changes.".to_owned()
                    } else {
                        "All files are saved.".to_owned()
                    }
                } else {
                    format!("Saved {saved} file(s).")
                };
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
            }
        }
        self.notify_panels(cx);
        cx.notify();
    }

    pub(super) fn schedule_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.notify_panels(cx);
        cx.notify();
        self.check_external_file_changes(window, cx);
    }

    pub(super) fn focus_lost(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.shared.documents.borrow_mut().save(file) {
            *self.shared.status.borrow_mut() = format!("Could not save file: {error}");
        }
        self.notify_panels(cx);
        cx.notify();
        self.check_external_file_changes(window, cx);
    }

    pub(super) fn observe_window_activation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.is_window_active() {
            self.check_external_file_changes(window, cx);
        } else {
            self.autosave(window, cx);
        }
    }

    pub(super) fn sync_external_state_on_open(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scan = self
            .shared
            .documents
            .borrow_mut()
            .scan_external_change_for(file, false);
        if scan.is_empty() {
            return;
        }
        for id in &scan.reloaded {
            self.push_document_to_analysis(*id);
            self.sync_document_views(*id, window, cx);
        }
        if !scan.reloaded.is_empty() {
            let name = self.document_file_name(file);
            *self.shared.status.borrow_mut() = format!("Reloaded {name} from disk.");
        }
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn check_external_file_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.external_tool_running {
            return;
        }
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return;
        };

        match probe_file(&project_path, self.project_file_fingerprint.as_ref()) {
            DiskProbe::Unchanged => {
                self.project_file_deleted_warned = false;
            }
            DiskProbe::MetadataOnlyChanged(fingerprint) => {
                self.project_file_fingerprint = Some(fingerprint);
                self.project_file_deleted_warned = false;
            }
            DiskProbe::Modified { fingerprint, .. } => {
                self.project_file_fingerprint = Some(fingerprint);
                self.project_file_deleted_warned = false;
                if !self.reload_external_project_file(window, cx) {
                    return;
                }
            }
            DiskProbe::Deleted => {
                if !self.project_file_deleted_warned {
                    self.project_file_deleted_warned = true;
                    let name = project_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy();
                    *self.shared.status.borrow_mut() =
                        format!("Project file {name} was deleted on disk.");
                    cx.notify();
                }
            }
            DiskProbe::Unreadable => {}
        }

        self.prune_closed_editor_panels(cx);
        let open_files = self
            .editor_panels
            .iter()
            .map(|entry| entry.panel.read(cx).file)
            .collect::<BTreeSet<_>>();

        let scan = self
            .shared
            .documents
            .borrow_mut()
            .scan_external_changes(&open_files);
        if scan.is_empty() {
            return;
        }

        let mut reloaded_names = Vec::new();
        for id in &scan.reloaded {
            self.push_document_to_analysis(*id);
            self.sync_document_views(*id, window, cx);
            reloaded_names.push(self.document_file_name(*id));
        }

        if !reloaded_names.is_empty() {
            *self.shared.status.borrow_mut() = if reloaded_names.len() == 1 {
                format!("Reloaded {} from disk.", reloaded_names[0])
            } else {
                format!("Reloaded {} files from disk.", reloaded_names.len())
            };
        } else if !scan.deleted.is_empty() {
            *self.shared.status.borrow_mut() = if scan.deleted.len() == 1 {
                let name = self.document_file_name(scan.deleted[0]);
                format!("{name} was deleted on disk.")
            } else {
                format!("{} files were deleted on disk.", scan.deleted.len())
            };
        }

        if !reloaded_names.is_empty() || !scan.deleted.is_empty() || !scan.resolved.is_empty() {
            self.notify_panels(cx);
            cx.notify();
        }

        if scan.open_modified.is_empty()
            || !window.is_window_active()
            || self.pending_dialog.is_some()
            || self.dialog_modal_blocked()
        {
            return;
        }

        let (open_ids, open_paths) = {
            let documents = self.shared.documents.borrow();
            let mut open_ids = Vec::new();
            let mut open_paths = Vec::new();
            for id in scan.open_modified {
                if let Some(document) = documents.get(id) {
                    open_ids.push(id);
                    open_paths.push(document.path.clone());
                }
            }
            (open_ids, open_paths)
        };
        if open_ids.is_empty() {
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
        let mut last_name = None;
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
                    last_name = Some(self.document_file_name(*id));
                    if reload {
                        self.push_document_to_analysis(*id);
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
                *self.shared.status.borrow_mut() = if resolved == 1 {
                    format!(
                        "Reloaded {} from disk.",
                        last_name.as_deref().unwrap_or("file")
                    )
                } else {
                    format!("Reloaded {resolved} file(s) from disk.")
                };
            } else {
                *self.shared.status.borrow_mut() = if resolved == 1 {
                    format!(
                        "Kept editor changes for {}.",
                        last_name.as_deref().unwrap_or("file")
                    )
                } else {
                    format!("Kept editor changes for {resolved} file(s).")
                };
            }
        }
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn keep_deleted_file_in_editor(&mut self, file: FileId, cx: &mut Context<Self>) {
        if self
            .shared
            .documents
            .borrow_mut()
            .keep_deleted_in_editor(file)
        {
            let name = self.document_file_name(file);
            *self.shared.status.borrow_mut() =
                format!("Keeping {name} in editor. Save to recreate on disk.");
            self.notify_panels(cx);
            cx.notify();
        }
    }

    fn reload_external_project_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.prune_closed_editor_panels(cx);
        let open_files = self
            .editor_panels
            .iter()
            .map(|entry| entry.panel.read(cx).file)
            .collect::<BTreeSet<_>>();
        let prior_open: HashMap<PathBuf, DocumentDiskSnapshot> = self
            .shared
            .documents
            .borrow()
            .iter()
            .filter(|document| !document.read_only && open_files.contains(&document.id))
            .map(|document| (document.path.clone(), document.disk_snapshot()))
            .collect();

        if !self.refresh_project_with_changes(window, cx, None, None, None) {
            cx.notify();
            return false;
        }

        let mut restored_ids = Vec::new();
        if !prior_open.is_empty() {
            let mut documents = self.shared.documents.borrow_mut();
            let mut deleted_ids = Vec::new();
            let mut snapshots_to_restore = Vec::new();
            for document in documents.iter() {
                let Some(snapshot) = prior_open.get(&document.path) else {
                    continue;
                };
                if snapshot.external_state == ExternalFileState::DeletedOnDisk
                    && !document.path.exists()
                {
                    deleted_ids.push(document.id);
                } else if document.disk_text() != snapshot.disk_text
                    && document.disk_text() != snapshot.text
                {
                    snapshots_to_restore.push((document.id, snapshot.clone()));
                }
            }
            for id in deleted_ids {
                documents.mark_external_state(id, ExternalFileState::DeletedOnDisk);
            }
            for (id, snapshot) in snapshots_to_restore {
                if documents.restore_disk_snapshot(id, snapshot) {
                    restored_ids.push(id);
                }
            }
        }

        for id in &restored_ids {
            self.push_document_to_analysis(*id);
            self.sync_document_views(*id, window, cx);
        }

        *self.shared.status.borrow_mut() = "Reloaded project file from disk.".to_owned();
        self.notify_panels(cx);
        cx.notify();
        !restored_ids.is_empty()
    }

    fn push_document_to_analysis(&self, id: FileId) {
        if let Some(document) = self.shared.documents.borrow().get(id).cloned()
            && let Some(session) = self.shared.session.borrow_mut().as_mut()
        {
            let _ = session.analysis.update_document(
                document.id,
                document.path,
                document.text,
                document.role,
                document.revision,
            );
        }
    }

    fn document_file_name(&self, id: FileId) -> String {
        self.shared
            .documents
            .borrow()
            .get(id)
            .and_then(|document| {
                document
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "file".to_owned())
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(super) fn handle_analysis_event(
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
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry.panel.update(cx, |panel, cx| {
                panel.apply_diagnostics(&event.diagnostics, cx);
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
}
