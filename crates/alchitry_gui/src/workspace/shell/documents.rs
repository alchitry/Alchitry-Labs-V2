use std::{
    collections::{BTreeSet, HashMap},
    io,
    path::PathBuf,
    time::Duration,
};

use alchitry_diagnostics::FileId;
use alchitry_project::delete_project_file;
use gpui_kit::*;

use crate::{
    services::{
        document::{DocumentDiskSnapshot, ExternalFileState},
        file_watcher::{DiskFingerprint, DiskProbe, probe_file},
    },
    ui::{ChoicePrompt, ConfirmationPrompt, DialogChoice},
};

use super::WorkspaceShell;

const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);
const RELOAD_FROM_DISK: &str = "Reload from Disk";
const KEEP_EDITOR_CHANGES: &str = "Keep Editor Changes";
const RESTORE_FROM_EDITOR: &str = "Restore from Editor";
const RESTORE_FILES: &str = "Restore Files";
const REMOVE_FROM_PROJECT: &str = "Remove from Project";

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

    pub(crate) fn apply_acf_document_edit(
        &mut self,
        file: FileId,
        new_text: String,
        status_message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (old_text, updated_doc) = {
            let mut documents = self.shared.documents.borrow_mut();
            let Some(existing) = documents.get(file) else {
                return false;
            };
            if existing.read_only {
                return false;
            }
            let old_text = self
                .navigation_history
                .has_file(file)
                .then(|| existing.text.clone());
            if !documents.update_text(file, new_text) {
                return false;
            }
            (old_text, documents.get(file).cloned())
        };
        let Some(document) = updated_doc else {
            return false;
        };
        if let Some(old_text) = old_text {
            self.remap_navigation_history_for_text_change(file, &old_text, &document.text);
        }
        if let Some(session) = self.shared.session.borrow_mut().as_mut() {
            let _ = session.analysis.update_document(
                document.id,
                document.path.clone(),
                document.text.clone(),
                document.role,
                document.revision,
            );
        }
        self.sync_document_views(file, window, cx);
        self.schedule_autosave(window, cx);
        *self.shared.status.borrow_mut() = status_message;
        self.notify_panels(cx);
        cx.notify();
        true
    }

    pub(crate) fn ensure_writable_acf_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<FileId> {
        let existing = {
            let documents = self.shared.documents.borrow();
            let mut writable: Vec<_> = documents
                .iter()
                .filter(|doc| doc.language == alchitry_project::Language::Acf && !doc.read_only)
                .map(|doc| (doc.id, doc.path.clone()))
                .collect();
            writable.sort_by(|a, b| a.1.cmp(&b.1));
            writable.first().map(|(id, _)| *id)
        };
        if existing.is_some() {
            return existing;
        }
        let project_path = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())?;
        let relative = std::path::Path::new("constraint/custom.acf");
        let created_path = alchitry_project::create_project_file(
            &project_path,
            relative,
            alchitry_project::NewFileKind::Acf,
            "// Pin and clock constraints\n",
        )
        .ok()?;
        let previous_build = self.shared.last_build.borrow().clone();
        self.refresh_project_preserving_overlays(window, cx, Some(created_path.clone()));
        if previous_build.is_some() && self.shared.last_build.borrow().is_none() {
            *self.shared.last_build.borrow_mut() = previous_build;
        }
        let created_canonical = created_path.canonicalize().ok();
        self.shared
            .documents
            .borrow()
            .iter()
            .find(|doc| {
                !doc.read_only
                    && (doc.path == created_path
                        || created_canonical
                            .as_ref()
                            .zip(doc.path.canonicalize().ok().as_ref())
                            .is_some_and(|(a, b)| a == b))
            })
            .map(|doc| doc.id)
    }

    pub(crate) fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismissed_external_hashes.clear();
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
        if let Err(error) = self.shared.documents.borrow_mut().autosave_all() {
            *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
        }
        self.refresh_git_status(cx);
        self.notify_panels(cx);
        cx.notify();
        self.check_external_file_changes(window, cx);
    }

    pub(super) fn focus_lost(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.shared.documents.borrow_mut().autosave(file) {
            *self.shared.status.borrow_mut() = format!("Could not save file: {error}");
        }
        self.refresh_git_status(cx);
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
            self.refresh_git_status(cx);
        } else {
            self.autosave(window, cx);
        }
    }

    pub(super) fn sync_external_state_on_open(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let old_text = self.navigation_history.has_file(file).then(|| {
            self.shared
                .documents
                .borrow()
                .get(file)
                .map(|doc| doc.text.clone())
        });
        let scan = self
            .shared
            .documents
            .borrow_mut()
            .scan_external_change_for(file, false);
        if scan.is_empty() {
            return true;
        }
        if scan.reloaded.contains(&file)
            && let Some(Some(old_text)) = old_text
        {
            let new_text = self
                .shared
                .documents
                .borrow()
                .get(file)
                .map(|doc| doc.text.clone());
            if let Some(new_text) = new_text {
                self.remap_navigation_history_for_text_change(file, &old_text, &new_text);
            }
        }
        for id in scan.resolved.iter().chain(scan.deleted.iter()) {
            self.dismissed_external_hashes.remove(id);
        }
        for id in &scan.reloaded {
            self.push_document_to_analysis(*id);
            self.sync_document_views(*id, window, cx);
        }
        if !scan.reloaded.is_empty() {
            let name = self.document_file_name(file);
            *self.shared.status.borrow_mut() = format!("Reloaded {name} from disk.");
        } else if !scan.deleted.is_empty() {
            let name = self.document_file_name(file);
            *self.shared.status.borrow_mut() = format!("{name} was deleted on disk.");
        }
        self.notify_panels(cx);
        cx.notify();
        true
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

        let open_files = self.open_editor_files(cx);
        let prior_texts = self.snapshot_tracked_document_texts();
        let scan = self
            .shared
            .documents
            .borrow_mut()
            .scan_external_changes(&open_files);
        if scan.is_empty() {
            return;
        }
        self.remap_navigation_history_from_snapshots(&prior_texts, &scan.reloaded);

        for id in scan.resolved.iter().chain(scan.deleted.iter()) {
            self.dismissed_external_hashes.remove(id);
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

        if !reloaded_names.is_empty()
            || !scan.deleted.is_empty()
            || !scan.resolved.is_empty()
            || !scan.open_modified.is_empty()
        {
            self.notify_panels(cx);
            cx.notify();
        }

        let unprompted: Vec<(FileId, u64)> = scan
            .open_modified
            .into_iter()
            .filter(|(id, hash)| self.dismissed_external_hashes.get(id) != Some(hash))
            .collect();

        if unprompted.is_empty()
            || !window.is_window_active()
            || self.pending_dialog.is_some()
            || self.dialog_modal_blocked()
        {
            return;
        }

        let (open_entries, open_paths) = {
            let documents = self.shared.documents.borrow();
            let mut open_entries = Vec::new();
            let mut open_paths = Vec::new();
            for (id, hash) in unprompted {
                if let Some(document) = documents.get(id) {
                    open_entries.push((id, hash));
                    open_paths.push(document.path.clone());
                }
            }
            (open_entries, open_paths)
        };
        if open_entries.is_empty() {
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
        self.open_dismissable_confirmation_dialog(
            "File changed on disk",
            ConfirmationPrompt::new(message, KEEP_EDITOR_CHANGES, RELOAD_FROM_DISK),
            window,
            cx,
            move |shell, choice, window, cx| {
                if shell.project_revision != project_revision {
                    return;
                }
                match choice {
                    Some(keep_changes) => {
                        let open_ids: Vec<FileId> =
                            open_entries.iter().map(|(id, _)| *id).collect();
                        for id in &open_ids {
                            shell.dismissed_external_hashes.remove(id);
                        }
                        shell.resolve_external_changes(&open_ids, !keep_changes, window, cx);
                    }
                    None => {
                        for (id, hash) in &open_entries {
                            shell.dismissed_external_hashes.insert(*id, *hash);
                        }
                        shell.notify_panels(cx);
                        cx.notify();
                    }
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
    ) -> bool {
        let mut resolved = 0;
        let mut all_ok = true;
        let mut last_name = None;
        for id in ids {
            let old_text = (reload && self.navigation_history.has_file(*id)).then(|| {
                self.shared
                    .documents
                    .borrow()
                    .get(*id)
                    .map(|doc| doc.text.clone())
            });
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
                    self.dismissed_external_hashes.remove(id);
                    last_name = Some(self.document_file_name(*id));
                    if reload {
                        if let Some(Some(old_text)) = old_text {
                            let new_text = self
                                .shared
                                .documents
                                .borrow()
                                .get(*id)
                                .map(|doc| doc.text.clone());
                            if let Some(new_text) = new_text {
                                self.remap_navigation_history_for_text_change(
                                    *id, &old_text, &new_text,
                                );
                            }
                        }
                        self.push_document_to_analysis(*id);
                        self.sync_document_views(*id, window, cx);
                    }
                }
                Ok(false) => {
                    self.dismissed_external_hashes.remove(id);
                }
                Err(error) => {
                    all_ok = false;
                    *self.shared.status.borrow_mut() =
                        format!("Could not resolve file change: {error}");
                }
            }
        }
        if resolved > 0 && all_ok {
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
        all_ok
    }

    pub(crate) fn restore_deleted_file(&mut self, file: FileId, cx: &mut Context<Self>) {
        self.restore_deleted_files(&[file], cx);
    }

    pub(super) fn restore_deleted_files(&mut self, ids: &[FileId], cx: &mut Context<Self>) -> bool {
        let mut restored = 0;
        let mut all_ok = true;
        let mut last_name = None;
        for id in ids {
            let result = self.shared.documents.borrow_mut().overwrite_disk(*id);
            match result {
                Ok(()) => {
                    restored += 1;
                    self.dismissed_external_hashes.remove(id);
                    last_name = Some(self.document_file_name(*id));
                }
                Err(error) => {
                    all_ok = false;
                    *self.shared.status.borrow_mut() = format!("Could not restore file: {error}");
                }
            }
        }
        if restored > 0 && all_ok {
            *self.shared.status.borrow_mut() = if restored == 1 {
                format!(
                    "Restored {} to disk.",
                    last_name.as_deref().unwrap_or("file")
                )
            } else {
                format!("Restored {restored} file(s) to disk.")
            };
        }
        self.notify_panels(cx);
        cx.notify();
        all_ok
    }

    pub(in crate::workspace) fn remove_deleted_files_from_project(
        &mut self,
        ids: &[FileId],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<(FileId, PathBuf, String)> = {
            let documents = self.shared.documents.borrow();
            ids.iter()
                .filter_map(|id| {
                    let doc = documents.get(*id)?;
                    let name = doc
                        .path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                        .unwrap_or_else(|| doc.path.display().to_string());
                    Some((*id, doc.path.clone(), name))
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }

        let project_path = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone());
        let project_file_exists = project_path.as_ref().is_some_and(|path| path.exists());

        for (id, path, _) in &targets {
            if project_file_exists
                && let Some(project_path) = project_path.as_ref()
                && let Err(error) = delete_project_file(project_path, path)
                && error.kind() != io::ErrorKind::NotFound
            {
                *self.shared.status.borrow_mut() =
                    format!("Could not update project file after external deletion: {error}");
            }
            self.shared.documents.borrow_mut().remove(*id);
            self.navigation_history.remove_file(*id);
            self.dismissed_external_hashes.remove(id);
            if let Some(session) = self.shared.session.borrow_mut().as_mut() {
                session.info.files.retain(|entry| entry.id != *id);
                if session.info.top_file == Some(*id) {
                    session.info.top_file = None;
                }
                let _ = session.analysis.remove_document(*id, path.clone());
            }
            if *self.shared.active_file.borrow() == Some(*id) {
                *self.shared.active_file.borrow_mut() = None;
            }
        }

        if project_file_exists && let Some(project_path) = project_path.as_ref() {
            self.project_file_fingerprint = DiskFingerprint::from_path(project_path)
                .ok()
                .map(|(_, fingerprint)| fingerprint);
        }

        let removed_ids: BTreeSet<FileId> = targets.iter().map(|(id, _, _)| *id).collect();
        let updated_diagnostics = {
            let mut diagnostics = self.shared.diagnostics.borrow_mut();
            diagnostics.retain(|diagnostic| !removed_ids.contains(&diagnostic.file));
            diagnostics.clone()
        };
        if let Some(session) = self.shared.session.borrow_mut().as_mut() {
            session.diagnostic_count = updated_diagnostics.len();
        }
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry.panel.update(cx, |panel, cx| {
                panel.apply_diagnostics(&updated_diagnostics, cx);
            });
        }

        self.project_panel_cache_key = None;
        *self.shared.status.borrow_mut() = if targets.len() == 1 {
            format!("Removed {} from project (deleted on disk).", targets[0].2)
        } else {
            format!("Removed {} deleted files from project.", targets.len())
        };
        self.notify_panels(cx);
        cx.notify();
    }

    pub(super) fn request_close_editor_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prune_closed_editor_panels(cx);
        let Some(file) = self
            .editor_panels
            .iter()
            .find(|entry| entry.panel.entity_id() == panel_id)
            .map(|entry| entry.panel.read(cx).file)
        else {
            return;
        };

        let open_count = self
            .editor_panels
            .iter()
            .filter(|entry| entry.panel.read(cx).file == file)
            .count();
        if open_count > 1 {
            self.finish_close_editor_panel(panel_id, window, cx);
            return;
        }

        // Probe disk right now so external deletions/edits since the last poll are caught.
        let scan = self
            .shared
            .documents
            .borrow_mut()
            .scan_external_change_for(file, true);
        if !scan.resolved.is_empty() || !scan.deleted.is_empty() {
            self.dismissed_external_hashes.remove(&file);
        }

        let Some((state, dirty, read_only)) = self
            .shared
            .documents
            .borrow()
            .get(file)
            .map(|doc| (doc.external_state, doc.dirty, doc.read_only))
        else {
            self.finish_close_editor_panel(panel_id, window, cx);
            return;
        };
        if read_only {
            self.finish_close_editor_panel(panel_id, window, cx);
            return;
        }

        if state == ExternalFileState::InSync && dirty {
            if let Err(error) = self.shared.documents.borrow_mut().autosave(file) {
                *self.shared.status.borrow_mut() = format!("Could not save file: {error}");
            }
            self.notify_panels(cx);
            cx.notify();
        }

        let Some((state, dirty)) = self
            .shared
            .documents
            .borrow()
            .get(file)
            .map(|doc| (doc.external_state, doc.dirty))
        else {
            self.finish_close_editor_panel(panel_id, window, cx);
            return;
        };

        let file_name = self.document_file_name(file);
        let project_revision = self.project_revision;

        if state.is_deleted() {
            let message = format!(
                "`{file_name}` was deleted on disk.\n\nRestore it from the editor or remove it from the project?"
            );
            self.open_choice_dialog(
                "File deleted on disk",
                ChoicePrompt::new(message, RESTORE_FROM_EDITOR, REMOVE_FROM_PROJECT, "Cancel")
                    .secondary_destructive(),
                window,
                cx,
                move |shell, choice, window, cx| {
                    if shell.project_revision != project_revision {
                        return;
                    }
                    match choice {
                        DialogChoice::Primary => {
                            if shell.restore_deleted_files(&[file], cx) {
                                shell.finish_close_editor_panel(panel_id, window, cx);
                            }
                        }
                        DialogChoice::Secondary => {
                            shell.finish_close_editor_panels_for_files(&[file], window, cx);
                            shell.remove_deleted_files_from_project(&[file], window, cx);
                        }
                        DialogChoice::Cancel => {}
                    }
                },
            );
            return;
        }

        if state == ExternalFileState::ModifiedOnDisk {
            let message = format!(
                "`{file_name}` changed outside the editor.\n\nKeep your editor changes or reload from disk before closing?"
            );
            self.open_choice_dialog(
                "File changed on disk",
                ChoicePrompt::new(message, KEEP_EDITOR_CHANGES, RELOAD_FROM_DISK, "Cancel"),
                window,
                cx,
                move |shell, choice, window, cx| {
                    if shell.project_revision != project_revision {
                        return;
                    }
                    match choice {
                        DialogChoice::Primary => {
                            if shell.resolve_external_changes(&[file], false, window, cx) {
                                shell.finish_close_editor_panel(panel_id, window, cx);
                            }
                        }
                        DialogChoice::Secondary => {
                            if shell.resolve_external_changes(&[file], true, window, cx) {
                                shell.finish_close_editor_panel(panel_id, window, cx);
                            }
                        }
                        DialogChoice::Cancel => {}
                    }
                },
            );
            return;
        }

        if dirty {
            let message = format!(
                "Could not save your changes to `{file_name}` before closing. Close anyway?"
            );
            self.open_confirmation_dialog(
                "Could not save changes",
                ConfirmationPrompt::new(message, "Close Anyway", "Cancel"),
                window,
                cx,
                move |shell, confirmed, window, cx| {
                    if shell.project_revision == project_revision && confirmed {
                        shell.finish_close_editor_panel(panel_id, window, cx);
                    }
                },
            );
            return;
        }

        self.finish_close_editor_panel(panel_id, window, cx);
    }

    pub(in crate::workspace) fn prepare_close_documents(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = self.shared.documents.borrow_mut().autosave_all() {
            *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
        }
        let open_files = self.open_editor_files(cx);
        let prior_texts = self.snapshot_tracked_document_texts();
        let scan = self
            .shared
            .documents
            .borrow_mut()
            .scan_external_changes(&open_files);
        self.remap_navigation_history_from_snapshots(&prior_texts, &scan.reloaded);
        for id in &scan.reloaded {
            self.push_document_to_analysis(*id);
            self.sync_document_views(*id, window, cx);
        }
        self.notify_panels(cx);
        cx.notify();
    }

    pub(in crate::workspace) fn has_unresolved_close_documents(&mut self, cx: &App) -> bool {
        let (deleted_files, modified_open) = self.unresolved_close_external_files(cx);
        !deleted_files.is_empty()
            || !modified_open.is_empty()
            || self.shared.documents.borrow().has_unsaved_changes()
    }

    pub(in crate::workspace) fn with_close_changes_resolved(
        &mut self,
        operation: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        continuation: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.prepare_close_documents(window, cx);
        let (deleted_files, modified_open) = self.unresolved_close_external_files(cx);
        let project_revision = self.project_revision;

        if !deleted_files.is_empty() {
            let paths = self.document_paths(&deleted_files);
            let single = deleted_files.len() == 1;
            let title = if single {
                "File deleted on disk"
            } else {
                "Files deleted on disk"
            };
            let restore_label = if single {
                RESTORE_FROM_EDITOR
            } else {
                RESTORE_FILES
            };
            let message = if single {
                format!(
                    "The following file was deleted on disk:\n\n{}\n\nRestore it from the editor or remove it from the project before you {operation}?",
                    paths.join("\n")
                )
            } else {
                format!(
                    "The following files were deleted on disk:\n\n{}\n\nRestore them from the editor or remove them from the project before you {operation}?",
                    paths.join("\n")
                )
            };
            self.open_choice_dialog(
                title,
                ChoicePrompt::new(message, restore_label, REMOVE_FROM_PROJECT, "Cancel")
                    .secondary_destructive(),
                window,
                cx,
                move |shell, choice, window, cx| {
                    if shell.project_revision != project_revision {
                        return;
                    }
                    match choice {
                        DialogChoice::Primary => {
                            if shell.restore_deleted_files(&deleted_files, cx) {
                                shell.with_close_changes_resolved(
                                    operation,
                                    window,
                                    cx,
                                    continuation,
                                );
                            }
                        }
                        DialogChoice::Secondary => {
                            shell.finish_close_editor_panels_for_files(&deleted_files, window, cx);
                            shell.remove_deleted_files_from_project(&deleted_files, window, cx);
                            shell.with_close_changes_resolved(operation, window, cx, continuation);
                        }
                        DialogChoice::Cancel => {}
                    }
                },
            );
            return;
        }

        if !modified_open.is_empty() {
            let paths = self.document_paths(&modified_open);
            let title = if modified_open.len() == 1 {
                "File changed on disk"
            } else {
                "Files changed on disk"
            };
            let message = format!(
                "The following open files changed outside the editor:\n\n{}\n\nKeep your editor changes or reload from disk before you {operation}?",
                paths.join("\n")
            );
            self.open_choice_dialog(
                title,
                ChoicePrompt::new(message, KEEP_EDITOR_CHANGES, RELOAD_FROM_DISK, "Cancel"),
                window,
                cx,
                move |shell, choice, window, cx| {
                    if shell.project_revision != project_revision {
                        return;
                    }
                    match choice {
                        DialogChoice::Primary => {
                            if shell.resolve_external_changes(&modified_open, false, window, cx) {
                                shell.with_close_changes_resolved(
                                    operation,
                                    window,
                                    cx,
                                    continuation,
                                );
                            }
                        }
                        DialogChoice::Secondary => {
                            if shell.resolve_external_changes(&modified_open, true, window, cx) {
                                shell.with_close_changes_resolved(
                                    operation,
                                    window,
                                    cx,
                                    continuation,
                                );
                            }
                        }
                        DialogChoice::Cancel => {}
                    }
                },
            );
            return;
        }

        self.with_unsaved_confirmation(operation, true, window, cx, continuation);
    }

    fn open_editor_files(&mut self, cx: &App) -> BTreeSet<FileId> {
        self.prune_closed_editor_panels(cx);
        self.editor_panels
            .iter()
            .map(|entry| entry.panel.read(cx).file)
            .collect()
    }

    fn unresolved_close_external_files(&mut self, cx: &App) -> (Vec<FileId>, Vec<FileId>) {
        let open_files = self.open_editor_files(cx);
        let documents = self.shared.documents.borrow();
        let mut deleted = Vec::new();
        let mut modified = Vec::new();
        for doc in documents.iter() {
            if doc.read_only {
                continue;
            }
            if doc.external_state.is_deleted() {
                deleted.push(doc.id);
            } else if open_files.contains(&doc.id)
                && doc.external_state == ExternalFileState::ModifiedOnDisk
            {
                modified.push(doc.id);
            }
        }
        (deleted, modified)
    }

    fn document_paths(&self, ids: &[FileId]) -> Vec<String> {
        let documents = self.shared.documents.borrow();
        ids.iter()
            .filter_map(|id| documents.get(*id).map(|doc| doc.path.display().to_string()))
            .collect()
    }

    fn reload_external_project_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let open_files = self.open_editor_files(cx);
        let prior_snapshots: HashMap<PathBuf, DocumentDiskSnapshot> = self
            .shared
            .documents
            .borrow()
            .iter()
            .filter(|document| {
                !document.read_only
                    && (open_files.contains(&document.id) || document.external_state.is_deleted())
            })
            .map(|document| (document.path.clone(), document.disk_snapshot()))
            .collect();

        if !self.refresh_project_with_changes(window, cx, None, None, None) {
            cx.notify();
            return false;
        }

        let mut restored_ids = Vec::new();
        if !prior_snapshots.is_empty() {
            let mut documents = self.shared.documents.borrow_mut();
            let mut deleted_states = Vec::new();
            let mut snapshots_to_restore = Vec::new();
            for document in documents.iter() {
                let Some(snapshot) = prior_snapshots.get(&document.path) else {
                    continue;
                };
                if snapshot.external_state.is_deleted() && !document.path.exists() {
                    deleted_states.push((document.id, snapshot.external_state));
                } else if document.disk_text() != snapshot.disk_text
                    && document.disk_text() != snapshot.text
                {
                    snapshots_to_restore.push((document.id, snapshot.clone()));
                }
            }
            for (id, state) in deleted_states {
                documents.mark_external_state(id, state);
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
                panel.refresh_inlay_hints_if_hls(cx);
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
        self.dismiss_references_overlay();
        let Some(panel) = self.active_editor_panel(window, cx) else {
            return;
        };
        panel.update(cx, |panel, cx| panel.open_rename_symbol(window, cx));
    }
}
