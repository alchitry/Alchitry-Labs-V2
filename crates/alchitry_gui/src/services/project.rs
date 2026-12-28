use std::{
    fs,
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_diagnostics::Diagnostic;
#[cfg(test)]
use alchitry_diagnostics::FileId;
use alchitry_library::{ComponentLibrary, Template, create_project};
#[cfg(test)]
use alchitry_project::ProjectFileInfo;
use alchitry_project::{FileRole, ProjectInfo, Workspace};
use alchitry_python::TyChecker;

use super::{analysis::AnalysisController, document::DocumentStore};

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFileGroup {
    pub name: &'static str,
    pub files: Vec<ProjectFileEntry>,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectFileEntry {
    pub id: FileId,
    pub path: PathBuf,
    pub label: String,
}

pub struct ProjectSession {
    pub analysis: AnalysisController,
    pub documents: DocumentStore,
    pub info: ProjectInfo,
    pub component_library: ComponentLibrary,
    pub diagnostic_count: usize,
    #[cfg_attr(test, allow(dead_code))]
    pub diagnostics_pending: bool,
}

#[derive(Clone, Debug)]
pub struct DocumentOverlay {
    pub path: PathBuf,
    pub text: String,
    pub role: FileRole,
}

impl ProjectSession {
    #[cfg(test)]
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        Self::open_with_library(path, &ComponentLibrary::default())
    }

    pub fn open_with_library(
        path: impl AsRef<Path>,
        component_library: &ComponentLibrary,
    ) -> Result<Self, String> {
        Self::open_with_library_mode(path, component_library, true)
    }

    /// Opens a project without running full workspace diagnostics synchronously.
    /// The background [`AnalysisController`] worker runs the initial diagnostic
    /// pass immediately and delivers results asynchronously via [`AnalysisEvent`].
    #[cfg_attr(test, allow(dead_code))]
    pub fn open_with_library_deferred(
        path: impl AsRef<Path>,
        component_library: &ComponentLibrary,
    ) -> Result<Self, String> {
        Self::open_with_library_mode(path, component_library, false)
    }

    fn open_with_library_mode(
        path: impl AsRef<Path>,
        component_library: &ComponentLibrary,
        compute_initial_diagnostics: bool,
    ) -> Result<Self, String> {
        let (canonical_path, text, _) = alchitry_project::upgrade_project_and_read(path.as_ref())
            .map_err(|error| error.to_string())?;
        let mut workspace = Workspace::new_empty();
        let info = workspace.load_project(canonical_path, text, component_library);
        let diagnostics: Vec<Diagnostic> = if compute_initial_diagnostics {
            workspace.diagnostics()
        } else {
            Vec::new()
        };
        let initial_top_ports = if compute_initial_diagnostics {
            workspace.top_ports()
        } else {
            None
        };
        let initial_hierarchy = if compute_initial_diagnostics {
            workspace.design_hierarchy_with_resolved_widths()
        } else {
            workspace.design_hierarchy()
        };
        let diagnostic_count = diagnostics.len();
        let documents = DocumentStore::from_project(&workspace, &info);
        if compute_initial_diagnostics {
            workspace.set_python_checker(TyChecker::new());
        }
        let analysis = AnalysisController::new_deferred(
            workspace,
            info.files.iter().map(|file| file.id),
            diagnostics,
            initial_top_ports,
            initial_hierarchy,
        );
        Ok(Self {
            analysis,
            documents,
            info,
            component_library: component_library.clone(),
            diagnostic_count,
            diagnostics_pending: !compute_initial_diagnostics,
        })
    }

    #[cfg(test)]
    pub fn create(
        template: &Template,
        name: &str,
        board: Board,
        destination: impl AsRef<Path>,
    ) -> Result<Self, String> {
        Self::create_with_library(
            template,
            name,
            board,
            destination,
            &ComponentLibrary::default(),
        )
    }

    pub fn create_with_library(
        template: &Template,
        name: &str,
        board: Board,
        destination: impl AsRef<Path>,
        component_library: &ComponentLibrary,
    ) -> Result<Self, String> {
        let path = create_project(&template.id, name, board, destination)
            .map_err(|error| error.to_string())?;
        Self::open_with_library(path, component_library)
    }

    #[cfg(test)]
    pub fn open_with_overlays(
        path: impl AsRef<Path>,
        overlays: impl IntoIterator<Item = DocumentOverlay>,
    ) -> Result<Self, String> {
        Self::open_with_overlays_and_library(path, overlays, &ComponentLibrary::default())
    }

    pub fn open_with_overlays_and_library(
        path: impl AsRef<Path>,
        overlays: impl IntoIterator<Item = DocumentOverlay>,
        component_library: &ComponentLibrary,
    ) -> Result<Self, String> {
        let mut session = Self::open_with_library(path, component_library)?;
        for overlay in overlays {
            let Some(file) = session
                .info
                .files
                .iter()
                .find(|file| file.path == overlay.path)
            else {
                continue;
            };
            let id = file.id;
            if !session.documents.update_text(id, overlay.text) {
                continue;
            }
            let Some(document) = session.documents.get(id).cloned() else {
                continue;
            };
            session
                .analysis
                .update_document(
                    id,
                    document.path,
                    document.text,
                    overlay.role,
                    document.revision,
                )
                .map_err(|error| error.to_string())?;
        }
        Ok(session)
    }

    #[cfg(test)]
    pub fn file_groups(&self) -> Vec<ProjectFileGroup> {
        let root = self.info.path.parent().unwrap_or_else(|| Path::new("."));
        let mut sources = Vec::new();
        let mut constraints = Vec::new();
        let mut tests = Vec::new();
        for file in &self.info.files {
            if file.role == FileRole::IpStub {
                continue;
            }
            let entry = project_file_entry(file, root);
            match file.role {
                FileRole::Test => tests.push(entry),
                _ if file.language.is_constraint() => constraints.push(entry),
                _ => sources.push(entry),
            }
        }
        for files in [&mut sources, &mut constraints, &mut tests] {
            files.sort_by(|left, right| left.path.cmp(&right.path));
        }
        [
            ProjectFileGroup {
                name: "Sources",
                files: sources,
            },
            ProjectFileGroup {
                name: "Constraints",
                files: constraints,
            },
            ProjectFileGroup {
                name: "Testbenches",
                files: tests,
            },
        ]
        .into_iter()
        .filter(|group| !group.files.is_empty())
        .collect()
    }
}

fn load_saved_workspace_without_python_checker(
    path: impl AsRef<Path>,
    component_library: &ComponentLibrary,
) -> Result<(Workspace, ProjectInfo), String> {
    let path =
        alchitry_toolchain::canonicalize_path(path.as_ref()).map_err(|error| error.to_string())?;
    let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
    let mut workspace = Workspace::new_empty();
    let info = workspace.load_project(path, text, component_library);
    Ok((workspace, info))
}

pub fn load_saved_workspace(path: impl AsRef<Path>) -> Result<(Workspace, ProjectInfo), String> {
    load_saved_workspace_with_library(path, &ComponentLibrary::default())
}

pub fn load_saved_workspace_with_library(
    path: impl AsRef<Path>,
    component_library: &ComponentLibrary,
) -> Result<(Workspace, ProjectInfo), String> {
    let (mut workspace, info) =
        load_saved_workspace_without_python_checker(path, component_library)?;
    workspace.set_python_checker(TyChecker::new());
    Ok((workspace, info))
}

#[cfg(test)]
fn project_file_entry(file: &ProjectFileInfo, root: &Path) -> ProjectFileEntry {
    let relative = file.path.strip_prefix(root).unwrap_or(&file.path);
    let label = relative
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| relative.display().to_string());
    ProjectFileEntry {
        id: file.id,
        path: relative.to_owned(),
        label,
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
    use alchitry_project::{FileRole, Language, NewFileKind, create_project_file};
    use serde_json::json;

    use super::{DocumentOverlay, ProjectSession};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-gui-project-test-{}-{id}",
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
    fn opens_materialized_template_into_direct_workspace_and_groups_files() {
        let template = list_templates()
            .unwrap()
            .into_iter()
            .find(|template| template.id.contains("Io V2 Demo"))
            .unwrap();
        let temp = TestDirectory::new();
        let destination = temp.0.join("IO Demo");
        let created = ProjectSession::create(
            &template,
            "IO Demo",
            template.compatible_boards[0],
            &destination,
        )
        .unwrap();
        let project_path = created.info.path;
        let mut project: serde_json::Value =
            serde_json::from_slice(&fs::read(&project_path).unwrap()).unwrap();
        project["project"]["testFiles"] = json!([{
            "file": {"type": "DiskFile", "path": "tests/test_counter.py"}
        }]);
        fs::write(&project_path, serde_json::to_vec_pretty(&project).unwrap()).unwrap();
        let session = ProjectSession::open(project_path).unwrap();

        assert_eq!(session.info.name, "IO Demo");
        assert_eq!(session.info.board, Some(template.compatible_boards[0]));
        assert!(!session.info.files.is_empty());
        assert!(
            session
                .file_groups()
                .iter()
                .any(|group| group.name == "Testbenches" && !group.files.is_empty())
        );
    }

    #[test]
    fn project_refresh_registers_files_and_reapplies_dirty_buffer_overlays() {
        let template = list_templates()
            .unwrap()
            .into_iter()
            .find(|template| template.id.contains("Base Project"))
            .unwrap();
        let temp = TestDirectory::new();
        let original = ProjectSession::create(
            &template,
            "Refresh Test",
            template.compatible_boards[0],
            temp.0.join("Refresh Test"),
        )
        .unwrap();
        let project_path = original.info.path.clone();
        let source = original
            .documents
            .iter()
            .find(|document| !document.read_only && document.language == Language::Lucid)
            .unwrap();
        let overlay = DocumentOverlay {
            path: source.path.clone(),
            text: format!("{}\n// unsaved overlay\n", source.text),
            role: source.role,
        };
        create_project_file(
            &project_path,
            "tests/new_test.py",
            NewFileKind::PythonTest,
            "# new testbench\n",
        )
        .unwrap();

        let mut refreshed =
            ProjectSession::open_with_overlays(&project_path, [overlay.clone()]).unwrap();
        let reopened = refreshed
            .documents
            .iter()
            .find(|document| document.path == overlay.path)
            .unwrap();
        assert_eq!(reopened.text, overlay.text);
        assert!(reopened.dirty);
        assert!(
            refreshed
                .info
                .files
                .iter()
                .any(|file| { file.role == FileRole::Test && file.path.ends_with("new_test.py") })
        );
        refreshed.analysis.start_background_thread();
        let event = refreshed
            .analysis
            .take_events()
            .unwrap()
            .recv_blocking()
            .unwrap();
        assert_eq!(event.sequence, 1);
        assert_eq!(event.generation, refreshed.analysis.generation());
    }

    #[test]
    fn open_rejects_incompatible_project_version_and_upgrades_older_version() {
        let temp = TestDirectory::new();
        let future_dir = temp.0.join("Future");
        fs::create_dir_all(&future_dir).unwrap();
        let future_alp = future_dir.join("Future.alp");
        let future_bytes = serde_json::to_vec_pretty(&json!({
            "project": {
                "type": "V1.5",
                "projectName": "Future",
                "board": "Alchitry Au",
                "sourceFiles": []
            }
        }))
        .unwrap();
        fs::write(&future_alp, &future_bytes).unwrap();
        let error = match ProjectSession::open(&future_alp) {
            Ok(_) => panic!("expected V1.5 project to be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("V1.5"), "{error}");
        assert_eq!(fs::read(&future_alp).unwrap(), future_bytes);

        let legacy_dir = temp.0.join("Legacy");
        fs::create_dir_all(legacy_dir.join("source")).unwrap();
        fs::write(
            legacy_dir.join("source/top.luc"),
            "module top (input clk) {}\n",
        )
        .unwrap();
        let legacy_alp = legacy_dir.join("Legacy.alp");
        fs::write(
            &legacy_alp,
            serde_json::to_vec_pretty(&json!({
                "project": {
                    "type": "V1.2",
                    "projectName": "Legacy",
                    "board": "Alchitry Au",
                    "sourceFiles": [
                        { "file": { "type": "DiskFile", "path": "source/top.luc" }, "top": true }
                    ],
                    "constraintFiles": [
                        { "file": { "type": "Component", "path": "Constraints/io.acf" } }
                    ],
                    "ipCores": []
                }
            }))
            .unwrap(),
        )
        .unwrap();
        let session = ProjectSession::open(&legacy_alp).unwrap();
        assert_eq!(
            session.info.version,
            Some(alchitry_project::ProjectVersion::V1_4)
        );
        let upgraded: serde_json::Value =
            serde_json::from_slice(&fs::read(&legacy_alp).unwrap()).unwrap();
        assert_eq!(upgraded["project"]["type"], "V1.4");
        assert_eq!(
            upgraded["project"]["constraintFiles"][0]["file"]["path"],
            "Constraints/io_v1.acf"
        );
    }
}
