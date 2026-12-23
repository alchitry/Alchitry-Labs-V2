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
            if self.is_open_path(&path) {
                continue;
            }
            let role = if self.extern_paths.contains(&path) {
                FileRole::Extern
            } else {
                FileRole::Source
            };
            let _ = self.load_from_disk(&path, role);
        }
        for path in self.extern_paths.clone() {
            if self.is_open_path(&path) {
                continue;
            }
            let _ = self.load_from_disk(&path, FileRole::Extern);
        }
        self.workspace.set_top(self.top_override.clone());
        self.workspace.set_board(self.board_override);
        self.project_changed = true;
    }

    fn load_project_text(&mut self, path: PathBuf, text: String) {
        let open_texts = self
            .open_documents
            .values()
            .filter_map(|(_, open_path, file_id)| {
                if *open_path == path || is_component_path(open_path) {
                    return None;
                }
                self.workspace
                    .file(*file_id)
                    .map(|file| (open_path.clone(), file.text.clone()))
            })
            .collect::<Vec<_>>();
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
            if self.is_open_path(&external) {
                continue;
            }
            let _ = self.load_from_disk(&external, FileRole::Extern);
        }
        for (open_path, open_text) in open_texts {
            let role = self.role_for_path(&open_path);
            if let Ok(file_id) = self
                .workspace
                .upsert_file(open_path.clone(), open_text, role)
            {
                self.file_ids.insert(open_path, file_id);
            }
        }
        self.refresh_file_ids();
        self.project_changed = true;
    }

    pub(crate) fn is_open_path(&self, path: &Path) -> bool {
        self.open_documents
            .values()
            .any(|(_, open_path, _)| open_path == path)
    }

    pub(crate) fn is_workspace_file(&self, path: &Path) -> bool {
        if self.extern_paths.contains(path) {
            return true;
        }
        if let Some(info) = self.workspace.project_info() {
            if normalize_path(&info.path) == path {
                return true;
            }
            return info
                .files
                .iter()
                .any(|file| normalize_path(&file.path) == path);
        }
        self.roots.iter().any(|root| path.starts_with(root))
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
        let decoded = percent_decode_utf8(url.path())?;
        return Ok(PathBuf::from(format!("alchitry-component:{decoded}")));
    }
    url.to_file_path()
        .map_err(|_| "document URI is not a local file".to_owned())
}

pub(crate) fn path_to_uri(path: &Path) -> Result<Uri, String> {
    if is_component_path(path) {
        let raw = path.to_string_lossy();
        let rest = raw.strip_prefix("alchitry-component:").unwrap_or(&raw);
        let encoded = format!("alchitry-component:{}", percent_encode_uri_path(rest));
        return encoded.parse::<Uri>().map_err(|error| error.to_string());
    }
    let url = url::Url::from_file_path(path)
        .map_err(|_| "workspace path cannot be represented as a file URI".to_owned())?;
    url.as_str()
        .parse::<Uri>()
        .map_err(|error| error.to_string())
}

fn percent_encode_uri_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        let unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn percent_decode_utf8(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2]))
        {
            decoded.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).map_err(|error| error.to_string())
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_boards::Board;
    use alchitry_project::FileRole;
    use lsp_types::{InitializeParams, Uri, WorkspaceFolder};
    use serde_json::json;

    use super::{ServerState, normalize_path, path_to_uri, uri_to_path};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "alchitry-lsp-state-{prefix}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(normalize_path(&path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn init_state(root: &Path, options: serde_json::Value) -> ServerState {
        let uri = path_to_uri(root).unwrap();
        let params = InitializeParams {
            workspace_folders: Some(vec![WorkspaceFolder {
                uri,
                name: "test".to_owned(),
            }]),
            initialization_options: Some(options),
            ..InitializeParams::default()
        };
        ServerState::new(params)
    }

    #[test]
    fn apply_options_parses_initial_and_incremental_settings() {
        let dir = TempDir::new("opts");
        let mut state = init_state(
            dir.path(),
            json!({
                "alchitry": {
                    "top": "custom_top",
                    "lint": false,
                    "board": "Alchitry Au",
                    "project": "sub/demo.alp",
                    "vivadoPath": "tools/vivado",
                    "iceCubePath": "tools/icecube",
                    "iceCubeLicense": "tools/license.dat",
                    "jobs": 0,
                    "componentPaths": ["libs"],
                    "externs": ["ext/stubs.sv"]
                }
            }),
        );

        assert_eq!(state.top_override.as_deref(), Some("custom_top"));
        assert!(!state.lint_enabled);
        assert_eq!(state.board_override, Board::from_name("Alchitry Au"));
        assert!(state.board_override.is_some());
        assert_eq!(
            state.project_setting,
            Some(normalize_path(&dir.path().join("sub/demo.alp")))
        );
        assert_eq!(
            state.build_config.vivado_path,
            Some(normalize_path(&dir.path().join("tools/vivado")))
        );
        assert_eq!(
            state.build_config.icecube_path,
            Some(normalize_path(&dir.path().join("tools/icecube")))
        );
        assert_eq!(
            state.build_config.icecube_license,
            Some(normalize_path(&dir.path().join("tools/license.dat")))
        );
        assert_eq!(state.build_config.jobs, 1);
        assert_eq!(
            state.component_paths,
            vec![normalize_path(&dir.path().join("libs"))]
        );
        assert!(
            state
                .extern_paths
                .contains(&normalize_path(&dir.path().join("ext/stubs.sv")))
        );

        // Incremental update leaves omitted settings intact and updates supplied ones.
        state.apply_options(
            &json!({
                "lint": true,
                "jobs": 4,
                "top": "   ",
                "vivadoPath": ""
            }),
            false,
        );
        assert!(state.lint_enabled);
        assert_eq!(state.build_config.jobs, 4);
        assert_eq!(state.top_override, None);
        assert_eq!(state.build_config.vivado_path, None);
        assert_eq!(state.board_override, Board::from_name("Alchitry Au"));
        assert!(state.board_override.is_some());
    }

    #[test]
    fn update_external_roles_downgrades_in_root_and_removes_out_of_root_externs() {
        let root = TempDir::new("ext-root");
        let outside = TempDir::new("ext-out");
        let in_root_file = root.path().join("stub_in.sv");
        let out_file = outside.path().join("stub_out.sv");
        fs::write(&in_root_file, "module stub_in; endmodule\n").unwrap();
        fs::write(&out_file, "module stub_out; endmodule\n").unwrap();

        let mut state = init_state(
            root.path(),
            json!({
                "externs": [
                    in_root_file.to_string_lossy(),
                    out_file.to_string_lossy()
                ]
            }),
        );
        let in_id = state.file_ids[&in_root_file];
        let out_id = state.file_ids[&out_file];
        assert_eq!(state.workspace.file(in_id).unwrap().role, FileRole::Extern);
        assert_eq!(state.workspace.file(out_id).unwrap().role, FileRole::Extern);

        let out_uri = path_to_uri(&out_file).unwrap();
        state.open_documents.insert(
            out_uri.as_str().to_owned(),
            (out_uri, out_file.clone(), out_id),
        );

        // Clear externs: in-root file reverts to Source; out-of-root file is removed.
        state.apply_options(&json!({ "externs": [] }), false);
        let new_in_id = state.file_ids[&in_root_file];
        assert_eq!(
            state.workspace.file(new_in_id).unwrap().role,
            FileRole::Source
        );
        assert!(!state.file_ids.contains_key(&out_file));
        assert!(state.open_documents.is_empty());
    }

    #[test]
    fn scan_roots_excludes_hidden_target_and_node_modules_and_transitions_from_alp_to_folder() {
        let dir = TempDir::new("scan");
        fs::create_dir_all(dir.path().join("source")).unwrap();
        fs::create_dir_all(dir.path().join(".hidden")).unwrap();
        fs::create_dir_all(dir.path().join("target")).unwrap();
        fs::create_dir_all(dir.path().join("node_modules")).unwrap();

        let top_path = dir.path().join("source/top.luc");
        let alp_path = dir.path().join("demo.alp");
        fs::write(&top_path, "module top () {}\n").unwrap();
        fs::write(dir.path().join(".hidden/ignored.luc"), "module h () {}\n").unwrap();
        fs::write(dir.path().join("target/ignored.luc"), "module t () {}\n").unwrap();
        fs::write(
            dir.path().join("node_modules/ignored.luc"),
            "module n () {}\n",
        )
        .unwrap();
        fs::write(
            &alp_path,
            r#"{
                "project": {
                    "type": "V1.3",
                    "projectName": "demo",
                    "board": "Alchitry Au",
                    "sourceFiles": [
                        { "file": { "type": "DiskFile", "path": "source/top.luc" }, "top": true }
                    ]
                }
            }"#,
        )
        .unwrap();

        let mut state = init_state(dir.path(), json!({}));
        assert_eq!(state.project_path.as_deref(), Some(alp_path.as_path()));
        assert!(state.file_ids.contains_key(&top_path));

        // Keep an unsaved edit open in top.luc, delete the .alp file, and rescan into folder mode.
        let edited = "module top () {\n    sig unsaved\n}\n".to_owned();
        let top_uri = path_to_uri(&top_path).unwrap();
        let (_, open_id) = state.upsert_text(&top_path, edited.clone()).unwrap();
        state.open_documents.insert(
            top_uri.as_str().to_owned(),
            (top_uri, top_path.clone(), open_id),
        );
        fs::remove_file(&alp_path).unwrap();

        state.scan_roots();
        assert_eq!(state.project_path, None);
        // Folder scan loaded source/top.luc and ignored excluded directories.
        assert!(state.file_ids.contains_key(&top_path));
        assert!(!state.file_ids.keys().any(|p| {
            let s = p.to_string_lossy();
            s.contains(".hidden") || s.contains("target") || s.contains("node_modules")
        }));
        // Rescan refreshed open_documents file_id to match workspace.
        let (_, _, tracked_id) = state.open_documents.values().next().unwrap();
        assert_eq!(*tracked_id, state.file_ids[&top_path]);
    }

    #[test]
    fn ensure_uri_lazy_loads_disk_files_and_components_and_errors_on_missing() {
        let dir = TempDir::new("ensure");
        let mut state = init_state(dir.path(), json!({}));

        // Create a file after initial scan and lazy-load it via ensure_uri.
        let late = dir.path().join("late.luc");
        fs::write(&late, "module late () {}\n").unwrap();
        let late_uri = path_to_uri(&late).unwrap();
        let (path, id) = state.ensure_uri(&late_uri).unwrap();
        assert_eq!(path, late);
        assert_eq!(state.ensure_uri(&late_uri).unwrap().1, id);

        // Component URI loads from built-in component library as Library role.
        let comp_uri: Uri = "alchitry-component:/Conditioning/reset_conditioner.luc"
            .parse()
            .unwrap();
        let (_, comp_id) = state.ensure_uri(&comp_uri).unwrap();
        assert_eq!(
            state.workspace.file(comp_id).unwrap().role,
            FileRole::Library
        );

        // Missing file and missing component return Err.
        let missing_uri = path_to_uri(&dir.path().join("missing.luc")).unwrap();
        assert!(state.ensure_uri(&missing_uri).is_err());
        let bad_comp: Uri = "alchitry-component:/DoesNotExist/foo.luc".parse().unwrap();
        assert!(state.ensure_uri(&bad_comp).is_err());
    }

    #[test]
    fn uri_and_path_helpers_handle_files_components_and_errors() {
        let dir = TempDir::new("uri");
        let file = dir.path().join("test.luc");
        fs::write(&file, "").unwrap();

        let uri = path_to_uri(&file).unwrap();
        assert_eq!(uri_to_path(&uri).unwrap(), file);

        let comp_path = Path::new("alchitry-component:/Conditioning/reset_conditioner.luc");
        assert_eq!(normalize_path(comp_path), comp_path);
        let comp_uri = path_to_uri(comp_path).unwrap();
        assert_eq!(uri_to_path(&comp_uri).unwrap(), comp_path);

        let http_uri: Uri = "https://example.com/file.luc".parse().unwrap();
        assert!(uri_to_path(&http_uri).is_err());

        assert!(path_to_uri(Path::new("relative/file.luc")).is_err());

        let normalized_rel = normalize_path(Path::new("Cargo.toml"));
        assert!(normalized_rel.is_absolute());
    }
}
