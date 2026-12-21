use std::{collections::BTreeMap, fs, io, path::PathBuf, time::SystemTime};

use alchitry_diagnostics::FileId;
use alchitry_project::{FileRole, Language, ProjectInfo, Workspace};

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
            let text = source.text.clone();
            let disk_text = fs::read_to_string(&file.path).unwrap_or_else(|_| text.clone());
            let disk_modified = fs::metadata(&file.path)
                .and_then(|metadata| metadata.modified())
                .ok();
            store.documents.insert(
                file.id,
                DocumentModel {
                    id: file.id,
                    path: file.path.clone(),
                    language: file.language,
                    role: file.role,
                    read_only: file
                        .path
                        .to_string_lossy()
                        .starts_with("alchitry-component:"),
                    saved_text: text.clone(),
                    disk_text,
                    disk_modified,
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
        document.disk_modified = fs::metadata(&document.path)
            .and_then(|metadata| metadata.modified())
            .ok();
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
    if document.disk_modified.is_some() && modified == document.disk_modified {
        return false;
    }
    fs::read_to_string(&document.path).is_ok_and(|text| text != document.disk_text)
}

fn write_document(document: &mut DocumentModel) -> io::Result<()> {
    fs::write(&document.path, &document.text)?;
    document.saved_text.clone_from(&document.text);
    document.disk_text.clone_from(&document.text);
    document.disk_modified = fs::metadata(&document.path)
        .and_then(|metadata| metadata.modified())
        .ok();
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
    use alchitry_project::{Language, Workspace};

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
    fn project_workspace_is_send_for_serialized_background_analysis() {
        fn assert_send<T: Send>() {}
        assert_send::<Workspace>();
    }
}
