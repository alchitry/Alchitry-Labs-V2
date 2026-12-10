use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use alchitry_boards::Board;
use alchitry_build::{BuildConfig, prepare as prepare_build, run_prepared};
use alchitry_diagnostics::{Diagnostic as CoreDiagnostic, FileId, LineIndex, Origin, Severity};
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Workspace};
use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionOptions, CompletionResponse,
    Diagnostic as LspDiagnostic, DiagnosticRelatedInformation, DiagnosticSeverity,
    DocumentFormattingParams, DocumentHighlight, DocumentHighlightKind, FileChangeType,
    GotoDefinitionResponse, Hover as LspHover, HoverContents, HoverProviderCapability,
    InitializeParams, Location, MarkupContent, MarkupKind, OneOf, Position,
    PublishDiagnosticsParams, Range, ReferenceParams, RenameOptions, RenameParams,
    ServerCapabilities, TextDocumentSyncCapability, TextDocumentSyncKind, TextDocumentSyncOptions,
    TextEdit, Uri,
};
use serde_json::{Value, json};
use text_size::{TextRange, TextSize};

const INVALID_PARAMS: i32 = -32602;
const METHOD_NOT_FOUND: i32 = -32601;
const INTERNAL_ERROR: i32 = -32603;

pub fn run_stdio() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (connection, io_threads) = Connection::stdio();
    let server_result = run(connection);
    let thread_result = io_threads
        .join()
        .map_err(|error| io::Error::other(error.to_string()));
    server_result.map_err(io::Error::other)?;
    thread_result?;
    Ok(())
}

pub fn run(connection: Connection) -> Result<(), String> {
    let initialization = connection
        .initialize(serde_json::to_value(server_capabilities()).map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?;
    let params: InitializeParams = serde_json::from_value(initialization)
        .map_err(|error| format!("invalid initialize parameters: {error}"))?;
    let mut state = ServerState::new(params);

    'server: loop {
        let first = connection
            .receiver
            .recv()
            .map_err(|error| error.to_string())?;
        let mut batch = vec![first];
        batch.extend(connection.receiver.try_iter());
        let mut diagnostics_dirty = false;

        for message in batch {
            match message {
                Message::Request(request) => {
                    if connection
                        .handle_shutdown(&request)
                        .map_err(|error| error.to_string())?
                    {
                        break 'server;
                    }
                    let response = match handle_request(&mut state, &request, &connection) {
                        Ok(result) => Response::new_ok(request.id.clone(), result),
                        Err(error) => {
                            Response::new_err(request.id.clone(), error.code, error.message)
                        }
                    };
                    connection
                        .sender
                        .send(Message::Response(response))
                        .map_err(|error| error.to_string())?;
                }
                Message::Notification(notification) => {
                    if notification.method == "exit" {
                        break 'server;
                    }
                    diagnostics_dirty |= handle_notification(&mut state, notification);
                }
                Message::Response(_) => {}
            }
        }

        if diagnostics_dirty {
            state.publish_diagnostics(&connection)?;
        }
        if state.project_changed {
            state.project_changed = false;
            connection
                .sender
                .send(Message::Notification(Notification::new(
                    "alchitry/projectChanged".to_owned(),
                    project_info_value(&state),
                )))
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn server_capabilities() -> ServerCapabilities {
    ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::FULL),
                ..TextDocumentSyncOptions::default()
            },
        )),
        document_formatting_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: Default::default(),
        })),
        definition_provider: Some(OneOf::Left(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some(vec![".".to_owned(), ":".to_owned()]),
            ..CompletionOptions::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        ..ServerCapabilities::default()
    }
}

struct ServerState {
    workspace: Workspace,
    roots: Vec<PathBuf>,
    project_setting: Option<PathBuf>,
    project_path: Option<PathBuf>,
    project_candidates: Vec<PathBuf>,
    component_paths: Vec<PathBuf>,
    component_library: ComponentLibrary,
    top_override: Option<String>,
    board_override: Option<Board>,
    lint_enabled: bool,
    extern_paths: HashSet<PathBuf>,
    file_ids: HashMap<PathBuf, FileId>,
    open_documents: HashMap<String, (Uri, PathBuf, FileId)>,
    versions: HashMap<String, i32>,
    published: HashSet<String>,
    project_changed: bool,
    build_config: BuildConfig,
    active_build: Option<ActiveBuild>,
}

struct ActiveBuild {
    cancelled: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
}

impl ServerState {
    #[allow(deprecated)]
    fn new(params: InitializeParams) -> Self {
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

        let mut state = Self {
            workspace: Workspace::new(),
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

    fn apply_options(&mut self, options: &Value, initial: bool) {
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
        if initial || options.get("tclshPath").is_some() {
            self.build_config.tclsh_path = option_command(options, "tclshPath", &root)
                .unwrap_or_else(|| PathBuf::from("tclsh"));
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

    fn scan_roots(&mut self) {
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

    fn load_from_disk(&mut self, path: &Path, role: FileRole) -> io::Result<FileId> {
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

    fn upsert_text(&mut self, path: &Path, text: String) -> Result<(PathBuf, FileId), String> {
        let path = normalize_path(path);
        let is_component = is_component_path(&path);
        let role = if is_component {
            FileRole::Library
        } else if self.extern_paths.contains(&path) {
            FileRole::Extern
        } else {
            FileRole::Source
        };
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

    fn ensure_uri(&mut self, uri: &Uri) -> Result<(PathBuf, FileId), String> {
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

    fn publish_diagnostics(&mut self, connection: &Connection) -> Result<(), String> {
        let diagnostics = self.workspace.diagnostics();
        let mut by_file: HashMap<FileId, Vec<LspDiagnostic>> = HashMap::new();
        for diagnostic in &diagnostics {
            let Some(file) = self.workspace.file(diagnostic.file) else {
                continue;
            };
            by_file
                .entry(diagnostic.file)
                .or_default()
                .push(convert_diagnostic(diagnostic, &file.text, &self.workspace));
        }

        let current: HashSet<_> = self.open_documents.keys().cloned().collect();
        for uri_key in current.union(&self.published) {
            let params = if let Some((uri, _, file_id)) = self.open_documents.get(uri_key) {
                PublishDiagnosticsParams {
                    uri: uri.clone(),
                    diagnostics: by_file.remove(file_id).unwrap_or_default(),
                    version: self.versions.get(uri_key).copied(),
                }
            } else {
                PublishDiagnosticsParams {
                    uri: uri_key.parse::<Uri>().map_err(|error| error.to_string())?,
                    diagnostics: Vec::new(),
                    version: None,
                }
            };
            connection
                .sender
                .send(Message::Notification(Notification::new(
                    "textDocument/publishDiagnostics".to_owned(),
                    serde_json::to_value(params).map_err(|error| error.to_string())?,
                )))
                .map_err(|error| error.to_string())?;
        }
        self.published = current;
        Ok(())
    }

    fn cancel_build(&self) -> bool {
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

fn handle_notification(state: &mut ServerState, notification: Notification) -> bool {
    match notification.method.as_str() {
        "initialized" => true,
        "textDocument/didOpen" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidOpenTextDocumentParams| {
                let uri = params.text_document.uri;
                let uri_key = uri.as_str().to_owned();
                let document_path = uri_to_path(&uri);
                let version = params.text_document.version;
                if let Ok(document_path) = document_path
                    && let Ok((path, file_id)) =
                        state.upsert_text(&document_path, params.text_document.text)
                {
                    state
                        .open_documents
                        .insert(uri_key.clone(), (uri.clone(), path, file_id));
                    state.versions.insert(uri_key, version);
                }
                true
            })
            .unwrap_or(false),
        "textDocument/didChange" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidChangeTextDocumentParams| {
                let uri = params.text_document.uri;
                if is_component_uri(&uri) {
                    return false;
                }
                let uri_key = uri.as_str().to_owned();
                let Some(change) = params.content_changes.last() else {
                    return false;
                };
                let Ok(path) = uri_to_path(&uri) else {
                    return false;
                };
                if let Ok((path, file_id)) = state.upsert_text(&path, change.text.clone()) {
                    state
                        .open_documents
                        .insert(uri_key.clone(), (uri, path, file_id));
                    state.versions.insert(uri_key, params.text_document.version);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false),
        "textDocument/didClose" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidCloseTextDocumentParams| {
                let uri = params.text_document.uri;
                let uri_key = uri.as_str();
                state.open_documents.remove(uri_key);
                state.versions.remove(uri_key);
                if is_component_uri(&uri) {
                    return true;
                }
                if let Ok(path) = uri_to_path(&uri) {
                    let path = normalize_path(&path);
                    if state.file_ids.contains_key(&path) {
                        let role = if state.extern_paths.contains(&path) {
                            FileRole::Extern
                        } else {
                            FileRole::Source
                        };
                        if let Ok(text) = fs::read_to_string(&path) {
                            let _ = state.workspace.upsert_file(path, text, role);
                        } else {
                            state.workspace.remove_file(&path);
                            state.file_ids.remove(&path);
                        }
                    }
                }
                true
            })
            .unwrap_or(false),
        "workspace/didChangeWatchedFiles" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidChangeWatchedFilesParams| {
                let mut changed = false;
                let mut project_changed = false;
                for event in params.changes {
                    let Ok(path) = uri_to_path(&event.uri) else {
                        continue;
                    };
                    let path = normalize_path(&path);
                    let is_open = state.open_documents.contains_key(event.uri.as_str());
                    project_changed |= has_extension(&path, "alp");
                    match event.typ {
                        FileChangeType::DELETED if !is_open => {
                            if state.file_ids.remove(&path).is_some() {
                                state.workspace.remove_file(&path);
                                changed = true;
                            }
                        }
                        FileChangeType::CREATED | FileChangeType::CHANGED if !is_open => {
                            let role = if state.extern_paths.contains(&path) {
                                FileRole::Extern
                            } else {
                                FileRole::Source
                            };
                            changed |= state.load_from_disk(&path, role).is_ok();
                        }
                        _ => {}
                    }
                }
                if project_changed {
                    state.scan_roots();
                    changed = true;
                }
                changed
            })
            .unwrap_or(false),
        "workspace/didChangeConfiguration" => serde_json::from_value(notification.params)
            .map(|params: lsp_types::DidChangeConfigurationParams| {
                state.apply_options(&params.settings, false);
                state.scan_roots();
                true
            })
            .unwrap_or(false),
        "alchitry/cancelBuild" => {
            state.cancel_build();
            false
        }
        _ => false,
    }
}

#[allow(clippy::mutable_key_type)]
fn handle_request(
    state: &mut ServerState,
    request: &Request,
    connection: &Connection,
) -> Result<Value, ServerError> {
    match request.method.as_str() {
        "alchitry/build" => start_build(state, request, connection),
        "alchitry/cancelBuild" => Ok(json!({ "cancelled": state.cancel_build() })),
        "textDocument/formatting" => {
            let params: DocumentFormattingParams = decode_params(&request.params)?;
            let (path, file_id) = state
                .ensure_uri(&params.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let current_text = file.text.clone();
            let formatted = state
                .workspace
                .format(file_id)
                .map_err(ServerError::invalid_params)?;
            if formatted == current_text {
                return Ok(json!([]));
            }
            let range = full_range(&current_text);
            let _ = path;
            Ok(serde_json::to_value(vec![TextEdit::new(range, formatted)])
                .map_err(ServerError::internal)?)
        }
        "textDocument/prepareRename" => {
            let params: lsp_types::TextDocumentPositionParams = decode_params(&request.params)?;
            let (path, file_id) = state
                .ensure_uri(&params.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let text = file.text.clone();
            let index = LineIndex::new(&text);
            let Some(offset) = index.offset_utf16(
                params.position.line as usize,
                params.position.character as usize,
            ) else {
                return Ok(Value::Null);
            };
            let Some(occurrence) = state.workspace.occurrence_at(file_id, offset) else {
                return Ok(Value::Null);
            };
            if state.workspace.definition(file_id, offset).is_none() {
                return Ok(Value::Null);
            }
            let _ = path;
            serde_json::to_value(range_for(&text, occurrence.range)).map_err(ServerError::internal)
        }
        "textDocument/rename" => {
            let params: RenameParams = decode_params(&request.params)?;
            let (path, file_id) = state
                .ensure_uri(&params.text_document_position.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let index = LineIndex::new(&file.text);
            let position = params.text_document_position.position;
            let Some(offset) =
                index.offset_utf16(position.line as usize, position.character as usize)
            else {
                return Err(ServerError::invalid_params(
                    "position is outside the document",
                ));
            };
            let raw_edits = state
                .workspace
                .rename(file_id, offset, &params.new_name)
                .map_err(ServerError::invalid_params)?;
            let mut changes = HashMap::new();
            for (edit_file, range, new_text) in raw_edits {
                let Some(file) = state.workspace.file(edit_file) else {
                    continue;
                };
                let uri = path_to_uri(&file.path).map_err(ServerError::internal)?;
                changes
                    .entry(uri)
                    .or_insert_with(Vec::new)
                    .push(TextEdit::new(range_for(&file.text, range), new_text));
            }
            let _ = path;
            serde_json::to_value(lsp_types::WorkspaceEdit {
                changes: Some(changes),
                document_changes: None,
                change_annotations: None,
            })
            .map_err(ServerError::internal)
        }
        "textDocument/definition" => {
            let params: lsp_types::TextDocumentPositionParams = decode_params(&request.params)?;
            let (path, file_id) = state
                .ensure_uri(&params.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let index = LineIndex::new(&file.text);
            let Some(offset) = index.offset_utf16(
                params.position.line as usize,
                params.position.character as usize,
            ) else {
                return Ok(Value::Null);
            };
            let Some(definition) = state.workspace.definition(file_id, offset) else {
                return Ok(Value::Null);
            };
            let Some(definition_file) = state.workspace.file(definition.file) else {
                return Ok(Value::Null);
            };
            let uri = path_to_uri(&definition_file.path).map_err(ServerError::internal)?;
            let _ = path;
            serde_json::to_value(GotoDefinitionResponse::Scalar(Location::new(
                uri,
                range_for(&definition_file.text, definition.range),
            )))
            .map_err(ServerError::internal)
        }
        "textDocument/completion" => {
            let params: lsp_types::CompletionParams = decode_params(&request.params)?;
            let position = params.text_document_position;
            let (_, file_id) = state
                .ensure_uri(&position.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let index = LineIndex::new(&file.text);
            let Some(offset) = index.offset_utf16(
                position.position.line as usize,
                position.position.character as usize,
            ) else {
                return Ok(json!([]));
            };
            let items = state
                .workspace
                .completions(file_id, offset)
                .into_iter()
                .map(|completion| {
                    let kind = match completion.detail.as_str() {
                        "Keyword" => CompletionItemKind::KEYWORD,
                        "Module" => CompletionItemKind::MODULE,
                        "Port" | "Parameter" | "Local symbol" => CompletionItemKind::VARIABLE,
                        _ => CompletionItemKind::TEXT,
                    };
                    CompletionItem {
                        label: completion.label,
                        kind: Some(kind),
                        detail: Some(completion.detail),
                        ..CompletionItem::default()
                    }
                })
                .collect();
            serde_json::to_value(CompletionResponse::Array(items)).map_err(ServerError::internal)
        }
        "textDocument/hover" => {
            let params: lsp_types::TextDocumentPositionParams = decode_params(&request.params)?;
            let (_, file_id) = state
                .ensure_uri(&params.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let text = file.text.clone();
            let index = LineIndex::new(&text);
            let Some(offset) = index.offset_utf16(
                params.position.line as usize,
                params.position.character as usize,
            ) else {
                return Ok(Value::Null);
            };
            let result = state.workspace.hover(file_id, offset).map(|hover| {
                let contents = if let Some(declaration) = hover.declaration {
                    let fence = match declaration.language {
                        alchitry_project::Language::Lucid => "lucid",
                        alchitry_project::Language::SystemVerilog
                        | alchitry_project::Language::SystemVerilogHeader => "systemverilog",
                        alchitry_project::Language::Acf => "acf",
                        alchitry_project::Language::Python => "python",
                        alchitry_project::Language::NativeConstraint(_)
                        | alchitry_project::Language::Alp => "text",
                    };
                    HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::Markdown,
                        value: format!("```{fence}\n{}\n```", declaration.line),
                    })
                } else {
                    HoverContents::Markup(MarkupContent {
                        kind: MarkupKind::PlainText,
                        value: hover.text,
                    })
                };
                LspHover {
                    contents,
                    range: Some(range_for(&text, hover.range)),
                }
            });
            serde_json::to_value(result).map_err(ServerError::internal)
        }
        "textDocument/references" => {
            let params: ReferenceParams = decode_params(&request.params)?;
            let position = params.text_document_position;
            let (path, file_id) = state
                .ensure_uri(&position.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let index = LineIndex::new(&file.text);
            let Some(offset) = index.offset_utf16(
                position.position.line as usize,
                position.position.character as usize,
            ) else {
                return Ok(json!([]));
            };
            let references = state.workspace.references(file_id, offset);
            let locations: Vec<_> = references
                .into_iter()
                .filter(|reference| params.context.include_declaration || !reference.decl)
                .filter_map(|reference| {
                    let file = state.workspace.file(reference.file)?;
                    let uri = path_to_uri(&file.path).ok()?;
                    Some(Location::new(uri, range_for(&file.text, reference.range)))
                })
                .collect();
            let _ = path;
            serde_json::to_value(locations).map_err(ServerError::internal)
        }
        "textDocument/documentHighlight" => {
            let params: lsp_types::TextDocumentPositionParams = decode_params(&request.params)?;
            let (path, file_id) = state
                .ensure_uri(&params.text_document.uri)
                .map_err(ServerError::invalid_params)?;
            let file = state
                .workspace
                .file(file_id)
                .ok_or_else(|| ServerError::invalid_params("document is unavailable"))?;
            let index = LineIndex::new(&file.text);
            let Some(offset) = index.offset_utf16(
                params.position.line as usize,
                params.position.character as usize,
            ) else {
                return Ok(json!([]));
            };
            let highlights: Vec<_> = state
                .workspace
                .references(file_id, offset)
                .into_iter()
                .filter(|occurrence| occurrence.file == file_id)
                .filter_map(|occurrence| {
                    let file = state.workspace.file(file_id)?;
                    Some(DocumentHighlight {
                        range: range_for(&file.text, occurrence.range),
                        kind: Some(DocumentHighlightKind::TEXT),
                    })
                })
                .collect();
            let _ = path;
            serde_json::to_value(highlights).map_err(ServerError::internal)
        }
        "alchitry/projectInfo" => Ok(project_info_value(state)),
        "alchitry/componentSource" => {
            let requested = request
                .params
                .get("uri")
                .or_else(|| request.params.get("path"))
                .and_then(Value::as_str)
                .ok_or_else(|| ServerError::invalid_params("expected a component URI or path"))?;
            let path = requested
                .parse::<Uri>()
                .ok()
                .filter(|uri| uri.as_str().starts_with("alchitry-component:"))
                .and_then(|uri| uri_to_path(&uri).ok())
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_else(|| requested.to_owned());
            let component = state
                .workspace
                .component_source(&path)
                .ok_or_else(|| ServerError::invalid_params("component source was not found"))?;
            Ok(json!({
                "uri": component.path,
                "name": component.name,
                "description": component.description,
                "text": component.text,
            }))
        }
        _ => Err(ServerError {
            code: METHOD_NOT_FOUND,
            message: format!("unsupported method: {}", request.method),
        }),
    }
}

fn start_build(
    state: &mut ServerState,
    request: &Request,
    connection: &Connection,
) -> Result<Value, ServerError> {
    if state
        .active_build
        .as_ref()
        .is_some_and(|build| build.running.load(Ordering::Acquire))
    {
        return Err(ServerError::invalid_params("a build is already running"));
    }
    let root = request
        .params
        .get("directory")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .or_else(|| state.project_path.clone())
        .or_else(|| state.roots.first().cloned())
        .ok_or_else(|| ServerError::invalid_params("no project or workspace directory is open"))?;
    let directory = if has_extension(&root, "alp") {
        root.parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build")
    } else {
        root.join("build")
    };
    let prepared = prepare_build(&mut state.workspace, &directory)
        .map_err(|error| ServerError::invalid_params(error.to_string()))?;
    let config = state.build_config.clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicBool::new(true));
    state.active_build = Some(ActiveBuild {
        cancelled: cancelled.clone(),
        running: running.clone(),
    });
    let sender = connection.sender.clone();
    thread::spawn(move || {
        let output_sender = sender.clone();
        let result = run_prepared(prepared, &config, &cancelled, |line| {
            let _ = output_sender.send(Message::Notification(Notification::new(
                "alchitry/buildOutput".to_owned(),
                json!({ "text": line }),
            )));
        });
        running.store(false, Ordering::Release);
        let result = match result {
            Ok(result) => json!({
                "success": true,
                "status": result.status.code(),
                "directory": result.prepared.directory.display().to_string(),
                "bitstream": result.bitstream.map(|path| path.display().to_string()),
                "timing": result.timing.map(|timing| json!({
                    "constraintsMet": timing.constraints_met,
                    "wnsNs": timing.wns_ns,
                    "tnsNs": timing.tns_ns,
                })),
            }),
            Err(error) => json!({ "success": false, "error": error.to_string() }),
        };
        let _ = sender.send(Message::Notification(Notification::new(
            "alchitry/buildFinished".to_owned(),
            result,
        )));
    });
    Ok(json!({ "started": true }))
}

fn project_info_value(state: &ServerState) -> Value {
    let Some(info) = state.workspace.project_info() else {
        return json!({
            "name": Value::Null,
            "board": Value::Null,
            "top": Value::Null,
            "files": [],
            "ipCores": [],
            "candidates": state.project_candidates.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
        });
    };
    let files = info
        .files
        .iter()
        .map(|file| {
            json!({
                "id": file.id.0,
                "path": file.path.display().to_string(),
                "uri": path_to_uri(&file.path).map(|uri| uri.to_string()).unwrap_or_default(),
                "language": format!("{:?}", file.language),
                "role": format!("{:?}", file.role),
            })
        })
        .collect::<Vec<_>>();
    let candidates = state
        .project_candidates
        .clone()
        .into_iter()
        .chain(if state.project_candidates.is_empty() {
            info.candidates.clone()
        } else {
            Vec::new()
        })
        .map(|path| {
            json!({
                "path": path.display().to_string(),
                "uri": path_to_uri(&path).map(|uri| uri.to_string()).unwrap_or_default(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "name": info.name,
        "board": info.board.map(Board::name),
        "top": info.top,
        "topFile": info.top_file.and_then(|id| state.workspace.file(id)).map(|file| {
            json!({
                "path": file.path.display().to_string(),
                "uri": path_to_uri(&file.path).map(|uri| uri.to_string()).unwrap_or_default(),
            })
        }),
        "files": files,
        "ipCores": info.ip_cores.iter().map(|core| {
            let path_value = |path: &Path| json!({
                "path": path.display().to_string(),
                "uri": path_to_uri(path).map(|uri| uri.to_string()).unwrap_or_default(),
            });
            let stub = core.stub.and_then(|id| state.workspace.file(id)).map(|file| json!({
                "id": file.id.0,
                "path": file.path.display().to_string(),
                "uri": path_to_uri(&file.path).map(|uri| uri.to_string()).unwrap_or_default(),
            }));
            json!({
                "name": core.name,
                "vlnv": core.vlnv,
                "part": core.part,
                "stub": stub,
                "xci": core.xci.as_deref().map(path_value),
                "files": core.files.iter().map(|path| path_value(path)).collect::<Vec<_>>(),
                "simSources": core.sim_sources.iter().map(|path| path_value(path)).collect::<Vec<_>>(),
                "generated": core.generated,
            })
        }).collect::<Vec<_>>(),
        "candidates": candidates,
    })
}

struct ServerError {
    code: i32,
    message: String,
}

impl ServerError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: INVALID_PARAMS,
            message: message.into(),
        }
    }

    fn internal(error: impl ToString) -> Self {
        Self {
            code: INTERNAL_ERROR,
            message: error.to_string(),
        }
    }
}

fn decode_params<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, ServerError> {
    serde_json::from_value(value.clone())
        .map_err(|error| ServerError::invalid_params(error.to_string()))
}

fn convert_diagnostic(
    diagnostic: &CoreDiagnostic,
    text: &str,
    workspace: &Workspace,
) -> LspDiagnostic {
    let index = LineIndex::new(text);
    let related_information = diagnostic.labels.iter().filter_map(|label| {
        let file = workspace.file(label.file)?;
        let uri = path_to_uri(&file.path).ok()?;
        Some(DiagnosticRelatedInformation {
            location: Location::new(uri, range_for(&file.text, label.range)),
            message: label.message.clone(),
        })
    });
    let mut message = diagnostic.message.clone();
    if !diagnostic.notes.is_empty() {
        message.push_str("\n\n");
        message.push_str(&diagnostic.notes.join("\n"));
    }
    LspDiagnostic {
        range: range_for_index(&index, diagnostic.range),
        severity: Some(match diagnostic.severity {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
            Severity::Info => DiagnosticSeverity::INFORMATION,
        }),
        code: Some(lsp_types::NumberOrString::String(
            diagnostic.code.to_owned(),
        )),
        code_description: None,
        source: Some(match diagnostic.origin {
            Origin::LucidSyntax => "Lucid syntax".to_owned(),
            Origin::LucidSemantic => "Lucid semantic".to_owned(),
            Origin::SystemVerilog => "SystemVerilog".to_owned(),
            Origin::Constraint => "Constraint".to_owned(),
            Origin::Project => "Alchitry Project".to_owned(),
            Origin::Translator => "Lucid translator".to_owned(),
        }),
        message,
        related_information: Some(related_information.collect()),
        tags: None,
        data: None,
    }
}

fn range_for(text: &str, range: TextRange) -> Range {
    range_for_index(&LineIndex::new(text), range)
}

fn range_for_index(index: &LineIndex, range: TextRange) -> Range {
    let (start_line, start_character) = index.line_col_utf16(range.start());
    let (end_line, end_character) = index.line_col_utf16(range.end());
    Range::new(
        Position::new(start_line as u32, start_character as u32),
        Position::new(end_line as u32, end_character as u32),
    )
}

fn full_range(text: &str) -> Range {
    let length = TextSize::from(text.len().min(u32::MAX as usize) as u32);
    range_for(text, TextRange::new(TextSize::from(0), length))
}

fn normalize_path(path: &Path) -> PathBuf {
    if is_component_path(path) {
        return path.to_owned();
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    fs::canonicalize(&absolute).unwrap_or(absolute)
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

fn option_command(options: &Value, key: &str, root: &Path) -> Option<PathBuf> {
    let value = options.get(key)?.as_str()?.trim();
    if value.is_empty() {
        return None;
    }
    let path = PathBuf::from(value);
    if path.is_absolute() || path.components().count() > 1 {
        let path = if path.is_absolute() {
            path
        } else {
            root.join(path)
        };
        Some(normalize_path(&path))
    } else {
        Some(path)
    }
}

fn uri_to_path(uri: &Uri) -> Result<PathBuf, String> {
    let url = url::Url::parse(uri.as_str()).map_err(|error| error.to_string())?;
    if uri.as_str().starts_with("alchitry-component:") {
        return Ok(PathBuf::from(format!("alchitry-component:{}", url.path())));
    }
    url.to_file_path()
        .map_err(|_| "document URI is not a local file".to_owned())
}

fn path_to_uri(path: &Path) -> Result<Uri, String> {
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

fn is_component_uri(uri: &Uri) -> bool {
    uri.as_str().starts_with("alchitry-component:")
}

fn is_component_path(path: &Path) -> bool {
    path.to_string_lossy().starts_with("alchitry-component:")
}

fn has_extension(path: &Path, extension: &str) -> bool {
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
