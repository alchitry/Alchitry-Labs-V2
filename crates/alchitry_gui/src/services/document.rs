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
    /// File was deleted from disk externally (whether open or closed) and has not yet been
    /// restored from the editor or removed from the project.
    DeletedOnDisk,
}

impl ExternalFileState {
    pub fn is_deleted(self) -> bool {
        self == Self::DeletedOnDisk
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
    /// Documents (open or closed) that newly entered `ExternalFileState::DeletedOnDisk`.
    pub deleted: Vec<FileId>,
    /// Documents whose external state resolved back to `ExternalFileState::InSync`
    /// (or transitioned out of `DeletedOnDisk`) without replacing the buffer text.
    pub resolved: Vec<FileId>,
}

impl ExternalChangeScan {
    pub fn is_empty(&self) -> bool {
        self.reloaded.is_empty()
            && self.open_modified.is_empty()
            && self.deleted.is_empty()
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

    #[cfg(not(test))]
    pub(crate) fn disk_fingerprint(&self) -> Option<&DiskFingerprint> {
        self.disk_fingerprint.as_ref()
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
    external_state_revision: u64,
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

    pub fn external_state_revision(&self) -> u64 {
        self.external_state_revision
    }

    pub fn get(&self, id: FileId) -> Option<&DocumentModel> {
        self.documents.get(&id)
    }

    pub fn remove(&mut self, id: FileId) -> Option<DocumentModel> {
        let removed = self.documents.remove(&id);
        if removed.is_some() {
            self.bump_external_state_revision();
        }
        removed
    }

    pub fn iter(&self) -> impl Iterator<Item = &DocumentModel> {
        self.documents.values()
    }

    #[cfg(test)]
    pub(crate) fn insert_for_test(
        &mut self,
        id: FileId,
        path: PathBuf,
        text: String,
        language: Language,
        role: FileRole,
        read_only: bool,
    ) {
        self.documents.insert(
            id,
            DocumentModel {
                id,
                path,
                language,
                role,
                read_only,
                external_state: ExternalFileState::InSync,
                saved_text: text.clone(),
                disk_text: text.clone(),
                disk_fingerprint: None,
                text,
                revision: 0,
                dirty: false,
            },
        );
    }

    pub fn open_read_only(&mut self, path: PathBuf, text: String) -> FileId {
        if let Some(existing) = self.documents.values().find(|doc| doc.path == path) {
            return existing.id;
        }
        let next_raw = self
            .documents
            .keys()
            .map(|id| id.0)
            .max()
            .map_or(100_000, |max| max.saturating_add(1).max(100_000));
        let id = FileId(next_raw);
        self.documents.insert(
            id,
            DocumentModel {
                id,
                path,
                language: Language::Alp,
                role: FileRole::Library,
                read_only: true,
                external_state: ExternalFileState::InSync,
                saved_text: text.clone(),
                disk_text: text.clone(),
                disk_fingerprint: None,
                text,
                revision: 0,
                dirty: false,
            },
        );
        id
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

    /// Saves a dirty document that is in sync with disk.
    #[cfg(test)]
    pub fn save(&mut self, id: FileId) -> io::Result<bool> {
        self.save_in_sync(id)
    }

    /// Automatically saves a document (timer, focus-lost, window blur) only when it is
    /// in sync with disk. Does not silently recreate deleted files or overwrite
    /// unresolved external changes.
    pub fn autosave(&mut self, id: FileId) -> io::Result<bool> {
        self.save_in_sync(id)
    }

    fn save_in_sync(&mut self, id: FileId) -> io::Result<bool> {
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
        if !can_save_state(document.external_state) || has_external_change(document) {
            return Ok(false);
        }
        let previous = document.external_state;
        write_document(document)?;
        if previous != document.external_state {
            self.bump_external_state_revision();
        }
        Ok(true)
    }

    pub fn external_changes(&self) -> Vec<FileId> {
        self.documents
            .values()
            .filter(|document| has_external_change(document))
            .map(|document| document.id)
            .collect()
    }

    /// Scans all writable project documents against disk:
    /// - Closed modified documents are automatically reloaded in-place.
    /// - Open modified documents (clean or dirty) are marked `ExternalFileState::ModifiedOnDisk`
    ///   and reported in `open_modified` without reloading or updating their tracked disk
    ///   fingerprint so the user can choose whether to reload or keep the editor state.
    /// - Externally deleted documents (open or closed) are kept in the store and marked
    ///   `ExternalFileState::DeletedOnDisk` so the project tree can flag them as missing,
    ///   the user can open them to restore or remove them, and closing prompts about them.
    pub fn scan_external_changes(&mut self, open_files: &BTreeSet<FileId>) -> ExternalChangeScan {
        let ids = self.documents.keys().copied().collect::<Vec<_>>();
        let mut scan = ExternalChangeScan::default();
        let mut state_changed = false;
        for id in ids {
            if let Some(document) = self.documents.get_mut(&id)
                && scan_document(document, open_files.contains(&id), &mut scan)
            {
                state_changed = true;
            }
        }
        if state_changed {
            self.bump_external_state_revision();
        }
        scan
    }

    /// Scans a single document against disk using the same rules as [`Self::scan_external_changes`].
    pub fn scan_external_change_for(&mut self, id: FileId, is_open: bool) -> ExternalChangeScan {
        let mut scan = ExternalChangeScan::default();
        let changed = self
            .documents
            .get_mut(&id)
            .is_some_and(|document| scan_document(document, is_open, &mut scan));
        if changed {
            self.bump_external_state_revision();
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
        let previous = document.external_state;
        document.text = text.clone();
        document.saved_text = text.clone();
        document.disk_text = text;
        document.disk_fingerprint = Some(fingerprint);
        document.external_state = ExternalFileState::InSync;
        document.revision = document.revision.saturating_add(1);
        document.dirty = false;
        if previous != document.external_state {
            self.bump_external_state_revision();
        }
        Ok(true)
    }

    pub fn mark_external_state(&mut self, id: FileId, state: ExternalFileState) {
        let changed = if let Some(document) = self.documents.get_mut(&id)
            && !document.read_only
            && document.external_state != state
        {
            document.external_state = state;
            true
        } else {
            false
        };
        if changed {
            self.bump_external_state_revision();
        }
    }

    pub(crate) fn restore_disk_snapshot(
        &mut self,
        id: FileId,
        snapshot: DocumentDiskSnapshot,
    ) -> bool {
        let (restored, state_changed) = {
            let Some(document) = self.documents.get_mut(&id) else {
                return false;
            };
            if document.read_only {
                return false;
            }
            let previous = document.external_state;
            document.text = snapshot.text;
            document.saved_text = snapshot.saved_text;
            document.disk_text = snapshot.disk_text;
            document.disk_fingerprint = snapshot.disk_fingerprint;
            document.dirty = snapshot.dirty;
            document.external_state = snapshot.external_state;
            document.revision = document.revision.saturating_add(1);
            (true, previous != document.external_state)
        };
        if state_changed {
            self.bump_external_state_revision();
        }
        restored
    }

    pub fn overwrite_disk(&mut self, id: FileId) -> io::Result<()> {
        let previous = {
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
            let previous = document.external_state;
            write_document(document)?;
            previous
        };
        if previous != ExternalFileState::InSync {
            self.bump_external_state_revision();
        }
        Ok(())
    }

    /// Saves all dirty documents that are in sync with disk.
    pub fn save_all(&mut self) -> io::Result<usize> {
        self.save_all_in_sync()
    }

    /// Automatically saves dirty documents that are in sync with disk.
    pub fn autosave_all(&mut self) -> io::Result<usize> {
        self.save_all_in_sync()
    }

    fn save_all_in_sync(&mut self) -> io::Result<usize> {
        let dirty = self
            .documents
            .values()
            .filter(|document| document.dirty)
            .map(|document| document.id)
            .collect::<Vec<_>>();
        let mut saved = 0;
        let mut state_changed = false;
        for id in dirty {
            let document = self
                .documents
                .get_mut(&id)
                .expect("dirty document remains open");
            if document.read_only
                || !can_save_state(document.external_state)
                || has_external_change(document)
            {
                continue;
            }
            let previous = document.external_state;
            write_document(document)?;
            if previous != document.external_state {
                state_changed = true;
            }
            saved += 1;
        }
        if state_changed {
            self.bump_external_state_revision();
        }
        Ok(saved)
    }

    fn bump_external_state_revision(&mut self) {
        self.external_state_revision = self.external_state_revision.saturating_add(1);
    }
}

fn can_save_state(state: ExternalFileState) -> bool {
    matches!(state, ExternalFileState::InSync)
}

fn scan_document(
    document: &mut DocumentModel,
    is_open: bool,
    scan: &mut ExternalChangeScan,
) -> bool {
    if document.read_only {
        return false;
    }
    let previous_state = document.external_state;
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
                return document.external_state != previous_state;
            }
            if text == document.text {
                document.saved_text = text.clone();
                document.disk_text = text;
                document.disk_fingerprint = Some(fingerprint);
                document.external_state = ExternalFileState::InSync;
                document.dirty = false;
                scan.resolved.push(document.id);
                return document.external_state != previous_state;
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
                document.external_state = ExternalFileState::ModifiedOnDisk;
                if previous_state.is_deleted() {
                    scan.resolved.push(document.id);
                }
                scan.open_modified
                    .push((document.id, fingerprint.content_hash));
            }
        }
        DiskProbe::Deleted => {
            if !document.external_state.is_deleted() {
                document.external_state = ExternalFileState::DeletedOnDisk;
                scan.deleted.push(document.id);
            }
        }
        DiskProbe::Unreadable => {}
    }
    document.external_state != previous_state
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
        assert!(scan.deleted.is_empty());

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
    fn scan_detects_external_deletion_and_restore_from_editor_writes_file_back_to_disk() {
        let (_temp, mut documents, source) = test_documents();
        let original = source.text.clone();
        let open_files = std::collections::BTreeSet::from([source.id]);
        let initial_rev = documents.external_state_revision();
        fs::remove_file(&source.path).unwrap();

        let scan = documents.scan_external_changes(&open_files);
        assert_eq!(scan.deleted, vec![source.id]);
        assert!(documents.external_state_revision() > initial_rev);
        let doc = documents.get(source.id).unwrap();
        assert_eq!(doc.external_state, super::ExternalFileState::DeletedOnDisk);
        assert_eq!(doc.text, original);

        // Subsequent scans do not repeatedly report the same deletion.
        assert!(documents.scan_external_changes(&open_files).is_empty());

        // Autosave and save_all must not silently recreate the deleted file.
        assert!(documents.update_text(source.id, format!("{original}// edited while deleted\n")));
        assert!(!documents.autosave(source.id).unwrap());
        assert_eq!(documents.autosave_all().unwrap(), 0);
        assert_eq!(documents.save_all().unwrap(), 0);
        assert!(!source.path.exists());

        // Restoring from editor writes the buffer back to disk and clears DeletedOnDisk.
        let rev_before_restore = documents.external_state_revision();
        documents.overwrite_disk(source.id).unwrap();
        assert!(documents.external_state_revision() > rev_before_restore);
        assert_eq!(
            fs::read_to_string(&source.path).unwrap(),
            format!("{original}// edited while deleted\n")
        );
        let restored = documents.get(source.id).unwrap();
        assert!(!restored.dirty);
        assert_eq!(restored.external_state, super::ExternalFileState::InSync);
        assert!(documents.scan_external_changes(&open_files).is_empty());

        // Deleting it again after restoring triggers the deletion state anew.
        fs::remove_file(&source.path).unwrap();
        let rescan = documents.scan_external_changes(&open_files);
        assert_eq!(rescan.deleted, vec![source.id]);
    }

    #[test]
    fn scan_marks_closed_deleted_documents_as_deleted_without_removing_them() {
        let (_temp, mut documents, source) = test_documents();
        let original = source.text.clone();
        fs::remove_file(&source.path).unwrap();

        let closed = std::collections::BTreeSet::new();
        let scan = documents.scan_external_changes(&closed);
        assert_eq!(scan.deleted, vec![source.id]);
        let doc = documents
            .get(source.id)
            .expect("closed deleted document remains in store");
        assert_eq!(doc.external_state, super::ExternalFileState::DeletedOnDisk);
        assert_eq!(doc.text, original);

        // Recreating the file externally with the same contents clears DeletedOnDisk.
        fs::write(&source.path, &original).unwrap();
        let rescan = documents.scan_external_changes(&closed);
        assert_eq!(rescan.resolved, vec![source.id]);
        assert_eq!(
            documents.get(source.id).unwrap().external_state,
            super::ExternalFileState::InSync
        );
    }

    #[test]
    fn external_edits_with_identical_mtime_are_detected() {
        let (_temp, documents, source) = test_documents();
        let original_mtime = fs::metadata(&source.path).unwrap().modified().unwrap();

        // Overwrite with different length and explicitly restore the original mtime.
        let longer = format!("{}// extra\n", source.text);
        fs::write(&source.path, &longer).unwrap();
        fs::File::options()
            .write(true)
            .open(&source.path)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        assert!(documents.external_changes().contains(&source.id));

        // Overwrite with identical length and identical mtime within the quantum.
        let mut same_len = source.text.clone().into_bytes();
        let idx = same_len
            .iter()
            .position(|b| b.is_ascii_alphabetic())
            .unwrap();
        same_len[idx] = if same_len[idx] == b'x' { b'y' } else { b'x' };
        fs::write(&source.path, &same_len).unwrap();
        fs::File::options()
            .write(true)
            .open(&source.path)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        assert!(documents.external_changes().contains(&source.id));
    }
}
