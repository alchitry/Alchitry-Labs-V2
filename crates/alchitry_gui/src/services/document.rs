use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::PathBuf,
};

use alchitry_diagnostics::FileId;
use alchitry_project::{FileRole, Language, ProjectInfo, Workspace};

use super::file_watcher::{DiskFingerprint, DiskProbe, probe_file};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExternalFileState {
    #[default]
    InSync,
    /// Open file was modified externally on disk and has not yet been reloaded or overwritten.
    ModifiedOnDisk,
    /// Open file was deleted from disk externally; inline banner is shown.
    DeletedOnDisk,
    /// User chose "Keep in Editor" after external deletion; buffer is dirty and requires
    /// an explicit save (or restore on close) to recreate the file on disk.
    KeptDeleted,
}

impl ExternalFileState {
    pub fn is_deleted(self) -> bool {
        matches!(self, Self::DeletedOnDisk | Self::KeptDeleted)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalChangeScan {
    /// Closed documents that were automatically reloaded from disk.
    pub reloaded: Vec<FileId>,
    /// Open documents (clean or dirty) modified externally on disk that require user
    /// confirmation to reload from disk or keep the editor state, paired with the
    /// observed on-disk content hash.
    pub open_modified: Vec<(FileId, u64)>,
    /// Open documents that newly entered `ExternalFileState::DeletedOnDisk`.
    pub open_deleted: Vec<FileId>,
    /// Closed documents that were deleted on disk and should be removed from the project.
    pub closed_deleted: Vec<FileId>,
    /// Documents whose external state resolved back to `ExternalFileState::InSync`
    /// without replacing the buffer text.
    pub resolved: Vec<FileId>,
}

impl ExternalChangeScan {
    pub fn is_empty(&self) -> bool {
        self.reloaded.is_empty()
            && self.open_modified.is_empty()
            && self.open_deleted.is_empty()
            && self.closed_deleted.is_empty()
            && self.resolved.is_empty()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct DocumentDiskSnapshot {
    pub text: String,
    pub saved_text: String,
    pub disk_text: String,
    pub disk_fingerprint: Option<DiskFingerprint>,
    pub dirty: bool,
    pub external_state: ExternalFileState,
}

#[derive(Clone, Debug)]
pub struct DocumentModel {
    pub id: FileId,
    pub path: PathBuf,
    pub language: Language,
    pub role: FileRole,
    pub text: String,
    pub revision: u64,
    pub dirty: bool,
    pub read_only: bool,
    pub external_state: ExternalFileState,
    saved_text: String,
    disk_text: String,
    disk_fingerprint: Option<DiskFingerprint>,
}

impl DocumentModel {
    pub fn disk_text(&self) -> &str {
        &self.disk_text
    }

    pub(crate) fn disk_snapshot(&self) -> DocumentDiskSnapshot {
        DocumentDiskSnapshot {
            text: self.text.clone(),
            saved_text: self.saved_text.clone(),
            disk_text: self.disk_text.clone(),
            disk_fingerprint: self.disk_fingerprint.clone(),
            dirty: self.dirty,
            external_state: self.external_state,
        }
    }
}

#[derive(Default)]
pub struct DocumentStore {
    documents: BTreeMap<FileId, DocumentModel>,
}

impl DocumentStore {
    pub fn from_project(workspace: &Workspace, project: &ProjectInfo) -> Self {
        let mut store = Self::default();
        for file in &project.files {
            let Some(source) = workspace.file(file.id) else {
                continue;
            };
            let read_only = matches!(
                file.role,
                FileRole::Library | FileRole::IpStub | FileRole::Primitive
            ) || file
                .path
                .to_string_lossy()
                .starts_with("alchitry-component:");
            let text = source.text.clone();
            let disk_fingerprint = if read_only {
                None
            } else {
                DiskFingerprint::from_path_and_text(&file.path, &text)
            };
            store.documents.insert(
                file.id,
                DocumentModel {
                    id: file.id,
                    path: file.path.clone(),
                    language: file.language,
                    role: file.role,
                    read_only,
                    external_state: ExternalFileState::InSync,
                    saved_text: text.clone(),
                    disk_text: text.clone(),
                    disk_fingerprint,
                    text,
                    revision: 0,
                    dirty: false,
                },
            );
        }
        store
    }

    pub fn get(&self, id: FileId) -> Option<&DocumentModel> {
        self.documents.get(&id)
    }

    pub fn remove(&mut self, id: FileId) -> Option<DocumentModel> {
        self.documents.remove(&id)
    }

    pub fn iter(&self) -> impl Iterator<Item = &DocumentModel> {
        self.documents.values()
    }

    pub fn update_text(&mut self, id: FileId, text: String) -> bool {
        let Some(document) = self.documents.get_mut(&id) else {
            return false;
        };
        if document.read_only || document.text == text {
            return false;
        }
        document.text = text;
        document.revision = document.revision.saturating_add(1);
        document.dirty =
            document.disk_fingerprint.is_none() || document.text != document.saved_text;
        true
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.documents.values().any(|document| document.dirty)
    }

    /// Explicitly saves a document (e.g. Ctrl+S / Save Files), including dirty files that
    /// were kept in the editor after external deletion (`ExternalFileState::KeptDeleted`).
    #[cfg(test)]
    pub fn save(&mut self, id: FileId) -> io::Result<bool> {
        self.save_with_mode(id, true)
    }

    /// Automatically saves a document (timer, focus-lost, window blur) only when it is
    /// in sync with disk. Does not silently recreate `KeptDeleted` files or overwrite
    /// unresolved external changes.
    pub fn autosave(&mut self, id: FileId) -> io::Result<bool> {
        self.save_with_mode(id, false)
    }

    fn save_with_mode(&mut self, id: FileId, allow_recreate_deleted: bool) -> io::Result<bool> {
        let Some(document) = self.documents.get_mut(&id) else {
            return Ok(false);
        };
        if !document.dirty {
            return Ok(false);
        }
        if document.read_only {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is read-only.", document.path.display()),
            ));
        }
        if !can_save_state(document.external_state, allow_recreate_deleted)
            || has_external_change(document)
        {
            return Ok(false);
        }
        write_document(document)?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn external_changes(&self) -> Vec<FileId> {
        self.documents
            .values()
            .filter(|document| has_external_change(document))
            .map(|document| document.id)
            .collect()
    }

    /// Scans all writable project documents against disk:
    /// - Closed modified documents are automatically reloaded in-place.
    /// - Closed deleted documents are reported in `closed_deleted` so they can be removed
    ///   from the project.
    /// - Open modified documents (clean or dirty) are marked `ExternalFileState::ModifiedOnDisk`
    ///   and reported in `open_modified` without reloading or updating their tracked disk
    ///   fingerprint so the user can choose whether to reload or keep the editor state.
    /// - Open externally deleted documents are marked `ExternalFileState::DeletedOnDisk`
    ///   unless the user already chose "Keep in Editor" (`ExternalFileState::KeptDeleted`).
    pub fn scan_external_changes(&mut self, open_files: &BTreeSet<FileId>) -> ExternalChangeScan {
        let ids = self.documents.keys().copied().collect::<Vec<_>>();
        let mut scan = ExternalChangeScan::default();
        for id in ids {
            if let Some(document) = self.documents.get_mut(&id) {
                scan_document(document, open_files.contains(&id), &mut scan);
            }
        }
        scan
    }

    /// Scans a single document against disk using the same rules as [`Self::scan_external_changes`].
    pub fn scan_external_change_for(&mut self, id: FileId, is_open: bool) -> ExternalChangeScan {
        let mut scan = ExternalChangeScan::default();
        if let Some(document) = self.documents.get_mut(&id) {
            scan_document(document, is_open, &mut scan);
        }
        scan
    }

    pub fn reload_from_disk(&mut self, id: FileId) -> io::Result<bool> {
        let Some(document) = self.documents.get_mut(&id) else {
            return Ok(false);
        };
        if document.read_only {
            return Ok(false);
        }
        let (text, fingerprint) = DiskFingerprint::from_path(&document.path)?;
        document.text = text.clone();
        document.saved_text = text.clone();
        document.disk_text = text;
        document.disk_fingerprint = Some(fingerprint);
        document.external_state = ExternalFileState::InSync;
        document.revision = document.revision.saturating_add(1);
        document.dirty = false;
        Ok(true)
    }

    /// Dismisses a `DeletedOnDisk` banner while keeping the buffer open and marked dirty so
    /// an explicit save (or restore on close) recreates the file on disk without autosave
    /// silently restoring it or re-triggering the deletion banner.
    pub fn keep_deleted_in_editor(&mut self, id: FileId) -> bool {
        let Some(document) = self.documents.get_mut(&id) else {
            return false;
        };
        if document.read_only {
            return false;
        }
        document.disk_fingerprint = None;
        document.disk_text.clear();
        document.saved_text.clear();
        document.external_state = ExternalFileState::KeptDeleted;
        document.dirty = true;
        true
    }

    pub fn mark_external_state(&mut self, id: FileId, state: ExternalFileState) {
        if let Some(document) = self.documents.get_mut(&id)
            && !document.read_only
        {
            document.external_state = state;
        }
    }

    pub(crate) fn restore_disk_snapshot(
        &mut self,
        id: FileId,
        snapshot: DocumentDiskSnapshot,
    ) -> bool {
        let Some(document) = self.documents.get_mut(&id) else {
            return false;
        };
        if document.read_only {
            return false;
        }
        document.text = snapshot.text;
        document.saved_text = snapshot.saved_text;
        document.disk_text = snapshot.disk_text;
        document.disk_fingerprint = snapshot.disk_fingerprint;
        document.dirty = snapshot.dirty;
        document.external_state = snapshot.external_state;
        document.revision = document.revision.saturating_add(1);
        true
    }

    pub fn overwrite_disk(&mut self, id: FileId) -> io::Result<()> {
        let Some(document) = self.documents.get_mut(&id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "document is no longer open",
            ));
        };
        if document.read_only {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is read-only.", document.path.display()),
            ));
        }
        write_document(document)
    }

    /// Explicitly saves all dirty documents, including `KeptDeleted` files.
    pub fn save_all(&mut self) -> io::Result<usize> {
        self.save_all_with_mode(true)
    }

    /// Automatically saves dirty documents that are in sync with disk.
    pub fn autosave_all(&mut self) -> io::Result<usize> {
        self.save_all_with_mode(false)
    }

    fn save_all_with_mode(&mut self, allow_recreate_deleted: bool) -> io::Result<usize> {
        let dirty = self
            .documents
            .values()
            .filter(|document| document.dirty)
            .map(|document| document.id)
            .collect::<Vec<_>>();
        let mut saved = 0;
        for id in dirty {
            let document = self
                .documents
                .get_mut(&id)
                .expect("dirty document remains open");
            if document.read_only
                || !can_save_state(document.external_state, allow_recreate_deleted)
                || has_external_change(document)
            {
                continue;
            }
            write_document(document)?;
            saved += 1;
        }
        Ok(saved)
    }
}

fn can_save_state(state: ExternalFileState, allow_recreate_deleted: bool) -> bool {
    match state {
        ExternalFileState::InSync => true,
        ExternalFileState::KeptDeleted => allow_recreate_deleted,
        ExternalFileState::ModifiedOnDisk | ExternalFileState::DeletedOnDisk => false,
    }
}

fn scan_document(document: &mut DocumentModel, is_open: bool, scan: &mut ExternalChangeScan) {
    if document.read_only {
        return;
    }
    match probe_file(&document.path, document.disk_fingerprint.as_ref()) {
        DiskProbe::Unchanged => {
            if document.external_state != ExternalFileState::InSync {
                document.external_state = ExternalFileState::InSync;
                scan.resolved.push(document.id);
            }
        }
        DiskProbe::MetadataOnlyChanged(fingerprint) => {
            document.disk_fingerprint = Some(fingerprint);
            if document.external_state != ExternalFileState::InSync {
                document.external_state = ExternalFileState::InSync;
                scan.resolved.push(document.id);
            }
        }
        DiskProbe::Modified { text, fingerprint } => {
            if document.disk_fingerprint.is_some() && text == document.disk_text {
                document.disk_fingerprint = Some(fingerprint);
                if document.external_state != ExternalFileState::InSync {
                    document.external_state = ExternalFileState::InSync;
                    scan.resolved.push(document.id);
                }
                return;
            }
            if text == document.text {
                document.saved_text = text.clone();
                document.disk_text = text;
                document.disk_fingerprint = Some(fingerprint);
                document.external_state = ExternalFileState::InSync;
                document.dirty = false;
                scan.resolved.push(document.id);
                return;
            }
            if !is_open {
                document.text = text.clone();
                document.saved_text = text.clone();
                document.disk_text = text;
                document.disk_fingerprint = Some(fingerprint);
                document.external_state = ExternalFileState::InSync;
                document.revision = document.revision.saturating_add(1);
                document.dirty = false;
                scan.reloaded.push(document.id);
            } else {
                let previous = document.external_state;
                document.external_state = ExternalFileState::ModifiedOnDisk;
                if previous.is_deleted() {
                    scan.resolved.push(document.id);
                }
                scan.open_modified
                    .push((document.id, fingerprint.content_hash));
            }
        }
        DiskProbe::Deleted => {
            if !is_open {
                scan.closed_deleted.push(document.id);
            } else if !document.external_state.is_deleted() {
                document.external_state = ExternalFileState::DeletedOnDisk;
                scan.open_deleted.push(document.id);
            }
        }
        DiskProbe::Unreadable => {}
    }
}

fn has_external_change(document: &DocumentModel) -> bool {
    if document.read_only {
        return false;
    }
    match probe_file(&document.path, document.disk_fingerprint.as_ref()) {
        DiskProbe::Modified { text, .. } => {
            if document.disk_fingerprint.is_some() {
                text != document.disk_text
            } else {
                text != document.text
            }
        }
        DiskProbe::Deleted => document.disk_fingerprint.is_some(),
        DiskProbe::Unchanged | DiskProbe::MetadataOnlyChanged(_) | DiskProbe::Unreadable => false,
    }
}

fn write_document(document: &mut DocumentModel) -> io::Result<()> {
    if let Some(parent) = document.path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&document.path, &document.text)?;
    document.saved_text.clone_from(&document.text);
    document.disk_text.clone_from(&document.text);
    document.disk_fingerprint = DiskFingerprint::from_path_and_text(&document.path, &document.text);
    document.external_state = ExternalFileState::InSync;
    document.dirty = false;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_library::list_templates;
    use alchitry_project::Language;

    use crate::services::project::ProjectSession;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-gui-document-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn shared_documents_track_dirty_revisions_save_and_protect_components() {
        let template = list_templates()
            .unwrap()
            .into_iter()
            .find(|template| template.id.contains("Base Project"))
            .unwrap();
        let temp = TestDirectory::new();
        let mut project = ProjectSession::create(
            &template,
            "Document Test",
            template.compatible_boards[0],
            temp.0.join("Document Test"),
        )
        .unwrap();
        let mut documents = std::mem::take(&mut project.documents);
        let source = documents
            .iter()
            .find(|document| !document.read_only && document.language == Language::Lucid)
            .unwrap()
            .clone();
        let original = source.text.clone();

        assert!(documents.update_text(source.id, format!("{original}// 😀\n")));
        assert!(documents.get(source.id).unwrap().dirty);
        assert_eq!(documents.get(source.id).unwrap().revision, 1);
        assert_eq!(documents.save_all().unwrap(), 1);
        assert_eq!(
            fs::read_to_string(&source.path).unwrap(),
            format!("{original}// 😀\n")
        );
        assert!(!documents.has_unsaved_changes());

        let component = documents
            .iter()
            .find(|document| document.read_only)
            .unwrap()
            .clone();
        assert!(!documents.update_text(component.id, "changed".to_owned()));
        assert!(!documents.get(component.id).unwrap().dirty);
    }

    fn test_documents() -> (TestDirectory, super::DocumentStore, super::DocumentModel) {
        let template = list_templates()
            .unwrap()
            .into_iter()
            .find(|template| template.id.contains("Base Project"))
            .unwrap();
        let temp = TestDirectory::new();
        let mut project = ProjectSession::create(
            &template,
            "Document Test",
            template.compatible_boards[0],
            temp.0.join("Document Test"),
        )
        .unwrap();
        let documents = std::mem::take(&mut project.documents);
        let source = documents
            .iter()
            .find(|document| !document.read_only && document.language == Language::Lucid)
            .unwrap()
            .clone();
        (temp, documents, source)
    }

    #[test]
    fn external_edits_are_detected_and_save_all_does_not_overwrite_them() {
        let (_temp, mut documents, source) = test_documents();
        let editor_text = format!("{}// editor\n", source.text);
        let external_text = format!("{}// external\n", source.text);
        assert!(documents.update_text(source.id, editor_text.clone()));
        fs::write(&source.path, &external_text).unwrap();

        assert_eq!(documents.external_changes(), vec![source.id]);
        assert_eq!(documents.save_all().unwrap(), 0);
        assert_eq!(fs::read_to_string(&source.path).unwrap(), external_text);
        assert!(documents.get(source.id).unwrap().dirty);

        documents.overwrite_disk(source.id).unwrap();
        assert_eq!(fs::read_to_string(&source.path).unwrap(), editor_text);
        assert!(documents.external_changes().is_empty());
    }

    #[test]
    fn reload_from_disk_updates_text_revision_and_clears_dirty_state() {
        let (_temp, mut documents, source) = test_documents();
        let external_text = format!("{}// external\n", source.text);
        assert!(documents.update_text(source.id, "editor changes".to_owned()));
        fs::write(&source.path, &external_text).unwrap();

        assert!(documents.reload_from_disk(source.id).unwrap());
        let reloaded = documents.get(source.id).unwrap();
        assert_eq!(reloaded.text, external_text);
        assert_eq!(reloaded.revision, 2);
        assert!(!reloaded.dirty);
        assert!(documents.external_changes().is_empty());
    }

    #[test]
    fn own_saves_are_not_reported_as_external_edits_and_read_only_files_are_ignored() {
        let (_temp, mut documents, source) = test_documents();
        assert!(documents.update_text(source.id, format!("{}// saved\n", source.text)));
        assert!(documents.save(source.id).unwrap());
        assert!(documents.external_changes().is_empty());

        let component = documents
            .iter()
            .find(|document| document.read_only)
            .unwrap()
            .clone();
        assert!(!documents.external_changes().contains(&component.id));
        let open_files = std::collections::BTreeSet::from([source.id, component.id]);
        assert!(documents.scan_external_changes(&open_files).is_empty());
    }

    #[test]
    fn scan_auto_reloads_closed_documents_and_updates_fingerprint() {
        let (_temp, mut documents, source) = test_documents();
        let updated = "module reloaded_closed () {}\n";
        fs::write(&source.path, updated).unwrap();

        let closed = std::collections::BTreeSet::new();
        let scan = documents.scan_external_changes(&closed);
        assert_eq!(scan.reloaded, vec![source.id]);
        assert!(scan.open_modified.is_empty());
        assert!(scan.open_deleted.is_empty());
        assert!(scan.closed_deleted.is_empty());

        let doc = documents.get(source.id).unwrap();
        assert_eq!(doc.text, updated);
        assert!(!doc.dirty);
        assert_eq!(doc.external_state, super::ExternalFileState::InSync);
        assert_eq!(doc.revision, 1);

        // Subsequent scan sees no changes.
        assert!(documents.scan_external_changes(&closed).is_empty());
    }

    #[test]
    fn scan_does_not_auto_reload_open_clean_or_dirty_documents() {
        let (_temp, mut documents, source) = test_documents();
        let original = source.text.clone();
        let disk_text = "module external_change () {}\n";
        fs::write(&source.path, disk_text).unwrap();

        let open_files = std::collections::BTreeSet::from([source.id]);

        // Clean open document is marked ModifiedOnDisk and reported in open_modified rather than auto-reloaded.
        let scan = documents.scan_external_changes(&open_files);
        assert!(scan.reloaded.is_empty());
        assert_eq!(
            scan.open_modified
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec![source.id]
        );
        let doc = documents.get(source.id).unwrap();
        assert_eq!(doc.text, original);
        assert!(!doc.dirty);
        assert_eq!(doc.external_state, super::ExternalFileState::ModifiedOnDisk);

        // Dirty open document is also reported in open_modified and save/autosave do not clobber disk.
        let local_text = format!("{original}// local unsaved\n");
        assert!(documents.update_text(source.id, local_text.clone()));
        let scan = documents.scan_external_changes(&open_files);
        assert!(scan.reloaded.is_empty());
        assert_eq!(
            scan.open_modified
                .iter()
                .map(|(id, _)| *id)
                .collect::<Vec<_>>(),
            vec![source.id]
        );
        assert!(!documents.autosave(source.id).unwrap());
        assert!(!documents.save(source.id).unwrap());
        assert_eq!(fs::read_to_string(&source.path).unwrap(), disk_text);

        // Choosing "Keep Editor Changes" overwrites disk and clears the external change.
        documents.overwrite_disk(source.id).unwrap();
        let doc = documents.get(source.id).unwrap();
        assert_eq!(doc.text, local_text);
        assert!(!doc.dirty);
        assert_eq!(doc.external_state, super::ExternalFileState::InSync);
        assert_eq!(fs::read_to_string(&source.path).unwrap(), local_text);
        assert!(documents.scan_external_changes(&open_files).is_empty());
    }

    #[test]
    fn scan_detects_external_deletion_and_keep_in_editor_requires_explicit_save_to_restore() {
        let (_temp, mut documents, source) = test_documents();
        let original = source.text.clone();
        let open_files = std::collections::BTreeSet::from([source.id]);
        fs::remove_file(&source.path).unwrap();

        let scan = documents.scan_external_changes(&open_files);
        assert_eq!(scan.open_deleted, vec![source.id]);
        assert!(scan.closed_deleted.is_empty());
        let doc = documents.get(source.id).unwrap();
        assert_eq!(doc.external_state, super::ExternalFileState::DeletedOnDisk);
        assert_eq!(doc.text, original);

        // Autosave and explicit save_all must not silently recreate the deleted file while banner is active.
        assert_eq!(documents.autosave_all().unwrap(), 0);
        assert_eq!(documents.save_all().unwrap(), 0);
        assert!(!source.path.exists());

        // Choosing "Keep in Editor" dismisses banner, marks dirty + KeptDeleted, and does not re-trigger.
        assert!(documents.keep_deleted_in_editor(source.id));
        let doc = documents.get(source.id).unwrap();
        assert_eq!(doc.external_state, super::ExternalFileState::KeptDeleted);
        assert!(doc.dirty);
        assert!(documents.scan_external_changes(&open_files).is_empty());

        // Background autosave must NOT silently recreate a KeptDeleted file on disk.
        assert!(!documents.autosave(source.id).unwrap());
        assert_eq!(documents.autosave_all().unwrap(), 0);
        assert!(!source.path.exists());
        assert!(documents.get(source.id).unwrap().dirty);

        // Explicit save recreates the file on disk and restores tracking.
        assert!(documents.save(source.id).unwrap());
        assert_eq!(fs::read_to_string(&source.path).unwrap(), original);
        let restored = documents.get(source.id).unwrap();
        assert!(!restored.dirty);
        assert_eq!(restored.external_state, super::ExternalFileState::InSync);
        assert!(documents.scan_external_changes(&open_files).is_empty());

        // Deleting it again after saving triggers the deletion warning anew.
        fs::remove_file(&source.path).unwrap();
        let rescan = documents.scan_external_changes(&open_files);
        assert_eq!(rescan.open_deleted, vec![source.id]);
    }

    #[test]
    fn scan_reports_closed_deleted_documents_separately_for_project_removal() {
        let (_temp, mut documents, source) = test_documents();
        fs::remove_file(&source.path).unwrap();

        let closed = std::collections::BTreeSet::new();
        let scan = documents.scan_external_changes(&closed);
        assert_eq!(scan.closed_deleted, vec![source.id]);
        assert!(scan.open_deleted.is_empty());
        assert!(documents.remove(source.id).is_some());
        assert!(documents.get(source.id).is_none());
    }
}
