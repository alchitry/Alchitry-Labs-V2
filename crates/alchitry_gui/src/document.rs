use std::{collections::BTreeMap, fs, io, path::PathBuf};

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
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} is read-only.", document.path.display()),
                ));
            }
            fs::write(&document.path, &document.text)?;
            document.saved_text.clone_from(&document.text);
            document.dirty = false;
            saved += 1;
        }
        Ok(saved)
    }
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

    use crate::project::ProjectSession;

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

    #[test]
    fn project_workspace_is_send_for_serialized_background_analysis() {
        fn assert_send<T: Send>() {}
        assert_send::<Workspace>();
    }
}
