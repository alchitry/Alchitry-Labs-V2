use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use alchitry_boards::Board;
use alchitry_build::BuildConfig;
use alchitry_diagnostics::FileId;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Workspace};
use alchitry_python::TyChecker;
use lsp_types::{InitializeParams, Uri};
use serde_json::Value;

pub(crate) struct ServerState {
    pub(crate) workspace: Workspace,
    pub(crate) roots: Vec<PathBuf>,
    pub(crate) project_setting: Option<PathBuf>,
    pub(crate) project_path: Option<PathBuf>,
    pub(crate) project_candidates: Vec<PathBuf>,
    pub(crate) component_paths: Vec<PathBuf>,
    pub(crate) component_library: ComponentLibrary,
    pub(crate) top_override: Option<String>,
    pub(crate) board_override: Option<Board>,
    pub(crate) lint_enabled: bool,
    pub(crate) extern_paths: HashSet<PathBuf>,
    pub(crate) file_ids: HashMap<PathBuf, FileId>,
    pub(crate) open_documents: HashMap<String, (Uri, PathBuf, FileId)>,
    pub(crate) versions: HashMap<String, i32>,
    pub(crate) published: HashSet<String>,
    pub(crate) project_changed: bool,
    pub(crate) build_config: BuildConfig,
    pub(crate) active_build: Option<ActiveBuild>,
}

pub(crate) struct ActiveBuild {
    pub(crate) cancelled: Arc<AtomicBool>,
    pub(crate) running: Arc<AtomicBool>,
}

impl ServerState {
    #[allow(deprecated)]
    pub(crate) fn new(params: InitializeParams) -> Self {
        let initialization_options = params.initialization_options.unwrap_or(Value::Null);
        let mut roots: Vec<_> = params
            .workspace_folders
            .unwrap_or_default()
            .into_iter()
            .filter_map(|folder| uri_to_path(&folder.uri).ok())
            .map(|path| normalize_path(&path))
            .collect();
        if roots.is_empty()
            && let Some(root_uri) = params.root_uri
            && let Ok(root) = uri_to_path(&root_uri)
        {
            roots.push(normalize_path(&root));
        }
        if roots.is_empty()
            && let Ok(root) = std::env::current_dir()
        {
            roots.push(normalize_path(&root));
        }
        roots.sort();
        roots.dedup();

        let mut workspace = Workspace::new();
        workspace.set_python_checker(TyChecker::new());
        let mut state = Self {
            workspace,
            roots,
            project_setting: None,
            project_path: None,
            project_candidates: Vec::new(),
            component_paths: Vec::new(),
            component_library: ComponentLibrary::default(),
            top_override: None,
            board_override: None,
            lint_enabled: true,
            extern_paths: HashSet::new(),
            file_ids: HashMap::new(),
            open_documents: HashMap::new(),
            versions: HashMap::new(),
            published: HashSet::new(),
            project_changed: false,
            build_config: BuildConfig::default(),
            active_build: None,
        };
        state.apply_options(&initialization_options, true);
        state.scan_roots();
        state
    }

    pub(crate) fn apply_options(&mut self, options: &Value, initial: bool) {
        let options = options.get("alchitry").unwrap_or(options);
        let top = options
            .get("top")
            .and_then(Value::as_str)
            .filter(|top| !top.trim().is_empty())
            .map(str::to_owned);
        if initial || options.get("top").is_some() {
            self.top_override = top.clone();
            self.workspace.set_top(top);
        }
        if let Some(lint) = options.get("lint").and_then(Value::as_bool) {
            self.lint_enabled = lint;
            self.workspace.set_lint_enabled(lint);
        } else if initial {
            self.lint_enabled = true;
            self.workspace.set_lint_enabled(true);
        }

        let root = self.roots.first().cloned().unwrap_or_default();
        if initial || options.get("vivadoPath").is_some() {
            self.build_config.vivado_path = option_path(options, "vivadoPath", &root);
        }
        if initial || options.get("iceCubePath").is_some() {
            self.build_config.icecube_path = option_path(options, "iceCubePath", &root);
        }
        if initial || options.get("iceCubeLicense").is_some() {
            self.build_config.icecube_license = option_path(options, "iceCubeLicense", &root);
        }
        if let Some(jobs) = options.get("jobs").and_then(Value::as_u64) {
            self.build_config.jobs = usize::try_from(jobs).unwrap_or(1).max(1);
        }

        if initial || options.get("project").is_some() {
            let root = self.roots.first().cloned().unwrap_or_default();
            self.project_setting = options
                .get("project")
                .and_then(Value::as_str)
                .filter(|project| !project.trim().is_empty())
                .map(PathBuf::from)
                .map(|path| {
                    let path = if path.is_absolute() {
                        path
                    } else {
                        root.join(path)
                    };
                    normalize_path(&path)
                });
        }

        if initial || options.get("board").is_some() {
            self.board_override = options
                .get("board")
                .and_then(Value::as_str)
                .and_then(Board::from_name);
            if self.project_path.is_none() {
                self.workspace.set_board(self.board_override);
            }
        }

        if let Some(paths) = options.get("componentPaths").and_then(Value::as_array) {
            let root = self.roots.first().cloned().unwrap_or_default();
            self.component_paths = paths
                .iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .map(|path| {
                    let path = if path.is_absolute() {
                        path
                    } else {
                        root.join(path)
                    };
                    normalize_path(&path)
                })
                .collect();
            self.component_library = ComponentLibrary::new(self.component_paths.clone());
        } else if initial {
            self.component_paths.clear();
            self.component_library = ComponentLibrary::default();
        }

        let new_externs = if let Some(paths) = options.get("externs").and_then(Value::as_array) {
            let root = self.roots.first().cloned().unwrap_or_default();
            paths
                .iter()
                .filter_map(Value::as_str)
                .map(PathBuf::from)
                .map(|path| {
                    let path = if path.is_absolute() {
                        path
                    } else {
                        root.join(path)
                    };
                    normalize_path(&path)
                })
                .collect()
        } else if initial {
            HashSet::new()
        } else {
            self.extern_paths.clone()
        };
        if !initial {
            self.update_external_roles(&new_externs);
        }
        self.extern_paths = new_externs;
    }

    fn update_external_roles(&mut self, new_externs: &HashSet<PathBuf>) {
        let previous = self.extern_paths.clone();
        for path in previous.difference(new_externs) {
            if self.roots.iter().any(|root| path.starts_with(root)) {
                if let Some(file_id) = self.file_ids.get(path).copied()
                    && let Some(file) = self.workspace.file(file_id)
                {
                    let text = file.text.clone();
                    if let Ok(file_id) =
                        self.workspace
                            .upsert_file(path.clone(), text, FileRole::Source)
                    {
                        self.file_ids.insert(path.clone(), file_id);
                    }
                }
            } else if self.file_ids.remove(path).is_some() {
                self.workspace.remove_file(path);
                self.open_documents
                    .retain(|_, (_, open_path, _)| open_path != path);
            }
        }
    }

    pub(crate) fn scan_roots(&mut self) {
        let mut candidates = Vec::new();
        for root in &self.roots {
            collect_projects(root, &mut candidates);
        }
        candidates.sort();
        candidates.dedup();
        self.project_candidates = candidates.clone();
        let selected_project = self
            .project_setting
            .clone()
            .or_else(|| candidates.first().cloned());
        if let Some(path) = selected_project
            && let Ok(text) = fs::read_to_string(&path)
        {
            self.load_project_text(path, text);
            return;
        }

        if self.project_path.is_some() {
            self.reset_workspace_for_folder_scan();
        }
        self.project_path = None;
        let mut paths = Vec::new();
        for root in &self.roots {
            collect_sources(root, &mut paths);
        }
        paths.sort();
        paths.dedup();
        for path in paths {
            let role = if self.extern_paths.contains(&path) {
                FileRole::Extern
            } else {
                FileRole::Source
            };
            let _ = self.load_from_disk(&path, role);
        }
        for path in self.extern_paths.clone() {
            let _ = self.load_from_disk(&path, FileRole::Extern);
        }
        self.workspace.set_top(self.top_override.clone());
        self.workspace.set_board(self.board_override);
        self.project_changed = true;
    }

    fn load_project_text(&mut self, path: PathBuf, text: String) {
        self.workspace
            .load_project(path.clone(), text, &self.component_library);
        self.project_path = Some(path);
        self.workspace.set_lint_enabled(self.lint_enabled);
        self.workspace.set_top(self.top_override.clone());
        if let Some(board) = self.board_override {
            self.workspace.set_board(Some(board));
        }
        self.refresh_file_ids();
        for external in self.extern_paths.clone() {
            let _ = self.load_from_disk(&external, FileRole::Extern);
        }
        self.project_changed = true;
    }

    fn refresh_file_ids(&mut self) {
        self.file_ids.clear();
        for file in self.workspace.files() {
            self.file_ids.insert(file.path.clone(), file.id);
        }
        for (_, path, file_id) in self.open_documents.values_mut() {
            if let Some(current) = self.file_ids.get(path) {
                *file_id = *current;
            }
        }
    }

    fn reset_workspace_for_folder_scan(&mut self) {
        let open_texts = self
            .open_documents
            .values()
            .filter_map(|(_, path, file_id)| {
                self.workspace
                    .file(*file_id)
                    .map(|file| (path.clone(), file.text.clone()))
            })
            .collect::<Vec<_>>();
        self.workspace = Workspace::new();
        self.workspace.set_python_checker(TyChecker::new());
        self.workspace.set_lint_enabled(self.lint_enabled);
        self.file_ids.clear();
        for (path, text) in open_texts {
            let role = if self.extern_paths.contains(&path) {
                FileRole::Extern
            } else {
                FileRole::Source
            };
            if let Ok(file_id) = self.workspace.upsert_file(path.clone(), text, role) {
                self.file_ids.insert(path, file_id);
            }
        }
        for (_, path, file_id) in self.open_documents.values_mut() {
            if let Some(current) = self.file_ids.get(path) {
                *file_id = *current;
            }
        }
    }

    pub(crate) fn load_from_disk(&mut self, path: &Path, role: FileRole) -> io::Result<FileId> {
        let path = normalize_path(path);
        let text = fs::read_to_string(&path)?;
        if has_extension(&path, "alp")
            && (self.project_path.as_ref() == Some(&path) || self.project_path.is_none())
        {
            self.load_project_text(path.clone(), text);
            return self
                .file_ids
                .get(&path)
                .copied()
                .ok_or_else(|| io::Error::other("loaded project file is unavailable"));
        }
        let file_id = self.workspace.upsert_file(path.clone(), text, role)?;
        self.file_ids.insert(path, file_id);
        Ok(file_id)
    }

    pub(crate) fn role_for_path(&self, path: &Path) -> FileRole {
        if is_component_path(path) {
            return FileRole::Library;
        }
        if let Some(file_id) = self.file_ids.get(path).copied()
            && let Some(existing) = self.workspace.file(file_id)
        {
            return existing.role;
        }
        if self.extern_paths.contains(path) {
            FileRole::Extern
        } else {
            FileRole::Source
        }
    }

    pub(crate) fn upsert_text(
        &mut self,
        path: &Path,
        text: String,
    ) -> Result<(PathBuf, FileId), String> {
        let path = normalize_path(path);
        let role = self.role_for_path(&path);
        let file_id = self
            .workspace
            .upsert_file(path.clone(), text.clone(), role)
            .map_err(|error| error.to_string())?;
        self.file_ids.insert(path.clone(), file_id);
        if has_extension(&path, "alp")
            && (self.project_path.as_ref() == Some(&path) || self.project_path.is_none())
        {
            self.load_project_text(path.clone(), text);
            let file_id = self
                .file_ids
                .get(&path)
                .copied()
                .ok_or_else(|| "loaded project file is unavailable".to_owned())?;
            return Ok((path, file_id));
        }
        Ok((path, file_id))
    }

    pub(crate) fn ensure_uri(&mut self, uri: &Uri) -> Result<(PathBuf, FileId), String> {
        let path = uri_to_path(uri)?;
        let path = normalize_path(&path);
        if let Some(file_id) = self.file_ids.get(&path).copied() {
            return Ok((path, file_id));
        }
        if is_component_path(&path) {
            let component = self
                .workspace
                .component_source(&path.to_string_lossy())
                .ok_or_else(|| "component source is unavailable".to_owned())?;
            let file_id = self
                .workspace
                .upsert_file(path.clone(), component.text, FileRole::Library)
                .map_err(|error| error.to_string())?;
            self.file_ids.insert(path.clone(), file_id);
            return Ok((path, file_id));
        }
        let role = if self.extern_paths.contains(&path) {
            FileRole::Extern
        } else {
            FileRole::Source
        };
        let file_id = self
            .load_from_disk(&path, role)
            .map_err(|error| error.to_string())?;
        Ok((path, file_id))
    }

    pub(crate) fn cancel_build(&self) -> bool {
        if let Some(build) = &self.active_build
            && build.running.load(Ordering::Acquire)
        {
            build.cancelled.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    if is_component_path(path) {
        return path.to_owned();
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let canonical = fs::canonicalize(&absolute).unwrap_or(absolute);
    if let Some(text) = canonical.to_str() {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let bytes = rest.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                return PathBuf::from(rest);
            }
        }
    }
    canonical
}

fn option_path(options: &Value, key: &str, root: &Path) -> Option<PathBuf> {
    let path = PathBuf::from(options.get(key)?.as_str()?.trim());
    if path.as_os_str().is_empty() {
        return None;
    }
    let path = if path.is_absolute() {
        path
    } else {
        root.join(path)
    };
    Some(normalize_path(&path))
}

pub(crate) fn uri_to_path(uri: &Uri) -> Result<PathBuf, String> {
    let url = url::Url::parse(uri.as_str()).map_err(|error| error.to_string())?;
    if uri.as_str().starts_with("alchitry-component:") {
        return Ok(PathBuf::from(format!("alchitry-component:{}", url.path())));
    }
    url.to_file_path()
        .map_err(|_| "document URI is not a local file".to_owned())
}

pub(crate) fn path_to_uri(path: &Path) -> Result<Uri, String> {
    if is_component_path(path) {
        return path
            .to_string_lossy()
            .parse::<Uri>()
            .map_err(|error| error.to_string());
    }
    let url = url::Url::from_file_path(path)
        .map_err(|_| "workspace path cannot be represented as a file URI".to_owned())?;
    url.as_str()
        .parse::<Uri>()
        .map_err(|error| error.to_string())
}

pub(crate) fn is_component_uri(uri: &Uri) -> bool {
    uri.as_str().starts_with("alchitry-component:")
}

fn is_component_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("alchitry-component:")
}

pub(crate) fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|actual| actual.eq_ignore_ascii_case(extension))
}

fn collect_projects(directory: &Path, projects: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.')
                || matches!(name.to_str(), Some("target" | "node_modules"))
            {
                continue;
            }
            collect_projects(&path, projects);
        } else if file_type.is_file() && has_extension(&path, "alp") {
            projects.push(normalize_path(&path));
        }
    }
}

fn collect_sources(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.')
                || matches!(name.to_str(), Some("target" | "node_modules"))
            {
                continue;
            }
            collect_sources(&path, files);
        } else if file_type.is_file() && supported_source(&path) {
            files.push(normalize_path(&path));
        }
    }
}

fn supported_source(path: &Path) -> bool {
    ["luc", "sv", "v", "svh", "vh", "acf", "xdc", "pcf", "sdc"]
        .iter()
        .any(|extension| has_extension(path, extension))
}
