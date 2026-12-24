use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use alchitry_diagnostics::FileId;
use alchitry_project::{FileRole, Language, ProjectInfo, Workspace};

/// Grace window during which matching `mtime` + file length still falls back to
/// a content comparison, preventing missed external edits on coarse filesystem
/// timestamp ticks (e.g. Linux coarse jiffies, NTFS, HFS+, FAT).
const MTIME_QUANTUM: Duration = Duration::from_secs(2);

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
    saved_text: String,
    disk_text: String,
    disk_modified: Option<SystemTime>,
    disk_len: Option<u64>,
    disk_recorded_at: Option<Instant>,
}

fn read_disk_fingerprint(path: &Path) -> (Option<SystemTime>, Option<u64>, Option<Instant>) {
    match fs::metadata(path) {
        Ok(metadata) => (
            metadata.modified().ok(),
            Some(metadata.len()),
            Some(Instant::now()),
        ),
        Err(_) => (None, None, None),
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
            let (disk_modified, disk_len, disk_recorded_at) = if read_only {
                (None, None, None)
            } else {
                read_disk_fingerprint(&file.path)
            };
            store.documents.insert(
                file.id,
                DocumentModel {
                    id: file.id,
                    path: file.path.clone(),
                    language: file.language,
                    role: file.role,
                    read_only,
                    saved_text: text.clone(),
                    disk_text: text.clone(),
                    disk_modified,
                    disk_len,
                    disk_recorded_at,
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
        document.dirty = document.text != document.saved_text;
        true
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.documents.values().any(|document| document.dirty)
    }

    pub fn save(&mut self, id: FileId) -> io::Result<bool> {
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
        if has_external_change(document) {
            return Ok(false);
        }
        write_document(document)?;
        Ok(true)
    }

    pub fn has_external_change(&self, id: FileId) -> bool {
        self.documents.get(&id).is_some_and(has_external_change)
    }

    pub fn external_changes(&self) -> Vec<FileId> {
        self.documents
            .values()
            .filter(|document| has_external_change(document))
            .map(|document| document.id)
            .collect()
    }

    pub fn reload_from_disk(&mut self, id: FileId) -> io::Result<bool> {
        let Some(document) = self.documents.get_mut(&id) else {
            return Ok(false);
        };
        if document.read_only {
            return Ok(false);
        }
        let text = fs::read_to_string(&document.path)?;
        document.text = text.clone();
        document.saved_text = text.clone();
        document.disk_text = text;
        let (disk_modified, disk_len, disk_recorded_at) = read_disk_fingerprint(&document.path);
        document.disk_modified = disk_modified;
        document.disk_len = disk_len;
        document.disk_recorded_at = disk_recorded_at;
        document.revision = document.revision.saturating_add(1);
        document.dirty = false;
        Ok(true)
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

    pub fn save_all(&mut self) -> io::Result<usize> {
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
            if document.read_only {
                continue;
            }
            if has_external_change(document) {
                continue;
            }
            write_document(document)?;
            saved += 1;
        }
        Ok(saved)
    }
}

fn has_external_change(document: &DocumentModel) -> bool {
    if document.read_only {
        return false;
    }
    let Ok(metadata) = fs::metadata(&document.path) else {
        return false;
    };
    let modified = metadata.modified().ok();
    let len = metadata.len();
    let past_mtime_quantum = document
        .disk_recorded_at
        .is_some_and(|recorded| recorded.elapsed() >= MTIME_QUANTUM);
    if past_mtime_quantum
        && document.disk_modified.is_some()
        && modified == document.disk_modified
        && document.disk_len == Some(len)
    {
        return false;
    }
    fs::read_to_string(&document.path).is_ok_and(|text| text != document.disk_text)
}

fn write_document(document: &mut DocumentModel) -> io::Result<()> {
    fs::write(&document.path, &document.text)?;
    document.saved_text.clone_from(&document.text);
    document.disk_text.clone_from(&document.text);
    let (disk_modified, disk_len, disk_recorded_at) = read_disk_fingerprint(&document.path);
    document.disk_modified = disk_modified;
    document.disk_len = disk_len;
    document.disk_recorded_at = disk_recorded_at;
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
        assert!(documents.has_external_change(source.id));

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
        assert!(documents.has_external_change(source.id));
    }
}
