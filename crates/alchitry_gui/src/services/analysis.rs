#[cfg(test)]
use std::thread;
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use alchitry_diagnostics::{Diagnostic, FileId, LineIndex, Origin, Severity};
use alchitry_project::{
    DesignHierarchy, FileRole, Language, PythonChecker, RenameTarget, SvFormatOptions, Workspace,
    WorkspaceCodeAction, WorkspaceCompletion, WorkspaceHover, WorkspaceInlayHint,
    constraints::TopPorts,
};
use gpui_kit::BackgroundExecutor;
use text_size::{TextRange, TextSize};

pub(crate) type WorkspaceTextEdit = (FileId, TextRange, String);

pub(crate) struct AnalysisController {
    sender: async_channel::Sender<AnalysisRequest>,
    events: Option<async_channel::Receiver<AnalysisEvent>>,
    diagnostics: Arc<Mutex<Vec<Diagnostic>>>,
    hierarchy: Arc<Mutex<DesignHierarchy>>,
    top_ports: Arc<Mutex<Option<TopPorts>>>,
    top_ports_revision: Arc<AtomicU64>,
    generation: u64,
    sequence: Arc<AtomicU64>,
    pending_worker: Option<WorkerState>,
}

struct WorkerState {
    workspace: Workspace,
    revisions: HashMap<FileId, u64>,
    receiver: async_channel::Receiver<AnalysisRequest>,
    events: async_channel::Sender<AnalysisEvent>,
    diagnostics: Arc<Mutex<Vec<Diagnostic>>>,
    hierarchy: Arc<Mutex<DesignHierarchy>>,
    top_ports: Arc<Mutex<Option<TopPorts>>>,
    top_ports_revision: Arc<AtomicU64>,
    generation: u64,
}

#[derive(Clone, Debug)]
#[cfg_attr(test, allow(dead_code))]
pub(crate) struct AnalysisEvent {
    pub generation: u64,
    pub sequence: u64,
    pub diagnostics: Vec<Diagnostic>,
    pub hierarchy: DesignHierarchy,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct DefinitionTarget {
    pub path: PathBuf,
    pub text: String,
    pub range: TextRange,
    pub origin_range: Option<TextRange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SvPreviewParam {
    pub name: String,
    pub default_expr: Option<String>,
    pub test_only: bool,
    pub constraint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SvPreviewModule {
    pub lucid_name: String,
    pub sv_name: String,
    pub sv_file_name: String,
    pub text: String,
    pub monomorphized: bool,
    pub inlined_params: Vec<SvPreviewParam>,
    pub param_errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SvPreviewDiagnostic {
    pub code: &'static str,
    pub message: String,
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SvPreviewOutput {
    pub modules: Vec<SvPreviewModule>,
    pub diagnostics: Vec<SvPreviewDiagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SymbolReference {
    pub file: FileId,
    pub path: PathBuf,
    pub range: TextRange,
    pub line: usize,
    pub column: usize,
    pub snippet: String,
    pub snippet_highlight: Range<usize>,
    pub decl: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReferencesResult {
    pub symbol_name: String,
    pub references: Vec<SymbolReference>,
}

enum AnalysisRequest {
    Refresh {
        sequence: u64,
    },
    InitialRefresh {
        sequence: u64,
        python_checker: Option<Box<dyn PythonChecker>>,
    },
    Update {
        file: FileId,
        path: PathBuf,
        text: String,
        role: FileRole,
        revision: u64,
        sequence: u64,
    },
    Remove {
        file: FileId,
        path: PathBuf,
        sequence: u64,
    },
    Completion {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<Vec<WorkspaceCompletion>, String>>,
    },
    Hover {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<Option<WorkspaceHover>, String>>,
    },
    InlayHints {
        file: FileId,
        range: Option<TextRange>,
        revision: u64,
        reply: async_channel::Sender<Result<Vec<WorkspaceInlayHint>, String>>,
    },
    Definition {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<Option<DefinitionTarget>, String>>,
    },
    Format {
        file: FileId,
        revision: u64,
        sv_options: Option<SvFormatOptions>,
        reply: async_channel::Sender<Result<String, String>>,
    },
    CodeActions {
        file: FileId,
        range: TextRange,
        revision: u64,
        reply: async_channel::Sender<Result<Vec<WorkspaceCodeAction>, String>>,
    },
    DocumentHighlights {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<Vec<TextRange>, String>>,
    },
    References {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<Option<ReferencesResult>, String>>,
    },
    PrepareRename {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<RenameTarget, String>>,
    },
    Rename {
        file: FileId,
        offset: TextSize,
        new_name: String,
        revision: u64,
        reply: async_channel::Sender<Result<Vec<WorkspaceTextEdit>, String>>,
    },
    TranslatePreview {
        file: FileId,
        revision: u64,
        param_overrides: HashMap<String, Vec<(String, String)>>,
        reply: async_channel::Sender<Result<SvPreviewOutput, String>>,
    },
}

impl AnalysisController {
    /// Creates an analysis controller whose worker is started later via
    /// [`Self::start_on_executor`] (or [`Self::start_background_thread`] in
    /// non-GPUI tests). Requests sent before startup are buffered in the
    /// unbounded request channel and processed once the worker starts.
    pub fn new_deferred(
        workspace: Workspace,
        files: impl IntoIterator<Item = FileId>,
        initial_diagnostics: Vec<Diagnostic>,
        initial_top_ports: Option<TopPorts>,
        initial_hierarchy: DesignHierarchy,
    ) -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = async_channel::unbounded();
        let (event_sender, events) = async_channel::unbounded();
        let diagnostics = Arc::new(Mutex::new(initial_diagnostics));
        let worker_diagnostics = diagnostics.clone();
        let hierarchy = Arc::new(Mutex::new(initial_hierarchy));
        let worker_hierarchy = hierarchy.clone();
        let top_ports = Arc::new(Mutex::new(initial_top_ports));
        let worker_top_ports = top_ports.clone();
        let top_ports_revision = Arc::new(AtomicU64::new(0));
        let worker_top_ports_revision = top_ports_revision.clone();
        let sequence = Arc::new(AtomicU64::new(0));
        let revisions = files.into_iter().map(|file| (file, 0)).collect();
        let pending_worker = Some(WorkerState {
            workspace,
            revisions,
            receiver,
            events: event_sender,
            diagnostics: worker_diagnostics,
            hierarchy: worker_hierarchy,
            top_ports: worker_top_ports,
            top_ports_revision: worker_top_ports_revision,
            generation,
        });
        Self {
            sender,
            events: Some(events),
            diagnostics,
            hierarchy,
            top_ports,
            top_ports_revision,
            generation,
            sequence,
            pending_worker,
        }
    }

    #[cfg(test)]
    pub fn new(
        workspace: Workspace,
        files: impl IntoIterator<Item = FileId>,
        initial_diagnostics: Vec<Diagnostic>,
        initial_top_ports: Option<TopPorts>,
    ) -> Self {
        let initial_hierarchy = workspace.design_hierarchy();
        let mut controller = Self::new_deferred(
            workspace,
            files,
            initial_diagnostics,
            initial_top_ports,
            initial_hierarchy,
        );
        controller.start_background_thread();
        controller
    }

    pub fn pending_name_map(&self) -> Option<alchitry_build::NameMap> {
        self.pending_worker.as_ref().map(|worker| {
            let mut name_map = worker.workspace.translate().name_map;
            let mut seen: std::collections::HashSet<String> = name_map
                .all_modules()
                .map(|m| m.sv_module.clone())
                .collect();
            for sv_mod in worker.workspace.sv_timing_name_map_modules() {
                if seen.insert(sv_mod.sv_module.clone()) {
                    name_map.sv_modules.push(sv_mod);
                }
            }
            name_map
        })
    }

    /// Starts the analysis worker on a dedicated GPUI scheduler session.
    ///
    /// Under `PlatformScheduler` (production), this runs on its own dedicated OS
    /// thread so heavy analysis does not starve the shared background pool.
    /// Under `TestScheduler` (GPUI UI tests), this runs deterministically on the
    /// test scheduler's own thread with no OS thread spawned.
    pub fn start_on_executor(&mut self, executor: &BackgroundExecutor) {
        let Some(worker) = self.pending_worker.take() else {
            return;
        };
        executor
            .scheduler_executor()
            .spawn_dedicated(move |_| worker.run_async())
            .detach();
    }

    #[cfg(test)]
    pub fn start_background_thread(&mut self) {
        let Some(worker) = self.pending_worker.take() else {
            return;
        };
        thread::Builder::new()
            .name("alchitry-workspace-analysis".to_owned())
            .spawn(move || worker.run_blocking())
            .expect("start workspace analysis worker");
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn current_sequence(&self) -> u64 {
        self.sequence.load(Ordering::Acquire)
    }

    pub fn take_events(&mut self) -> Option<async_channel::Receiver<AnalysisEvent>> {
        self.events.take()
    }

    pub fn diagnostics(&self) -> Vec<Diagnostic> {
        self.diagnostics
            .lock()
            .map(|diagnostics| diagnostics.clone())
            .unwrap_or_default()
    }

    pub fn hierarchy(&self) -> DesignHierarchy {
        self.hierarchy
            .lock()
            .map(|hierarchy| hierarchy.clone())
            .unwrap_or_default()
    }

    pub fn top_ports(&self) -> Option<TopPorts> {
        self.top_ports
            .lock()
            .ok()
            .and_then(|top_ports| top_ports.clone())
    }

    pub fn top_ports_revision(&self) -> u64 {
        self.top_ports_revision.load(Ordering::Acquire)
    }

    pub fn refresh_diagnostics(&self) -> Result<u64, String> {
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        self.sender
            .send_blocking(AnalysisRequest::Refresh { sequence })
            .map_err(|error| error.to_string())?;
        Ok(sequence)
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn refresh_initial(
        &self,
        python_checker: Option<Box<dyn PythonChecker>>,
    ) -> Result<u64, String> {
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        self.sender
            .send_blocking(AnalysisRequest::InitialRefresh {
                sequence,
                python_checker,
            })
            .map_err(|error| error.to_string())?;
        Ok(sequence)
    }

    pub fn update_document(
        &self,
        file: FileId,
        path: PathBuf,
        text: String,
        role: FileRole,
        revision: u64,
    ) -> Result<u64, String> {
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        self.sender
            .send_blocking(AnalysisRequest::Update {
                file,
                path,
                text,
                role,
                revision,
                sequence,
            })
            .map_err(|error| error.to_string())?;
        Ok(sequence)
    }

    pub fn remove_document(&self, file: FileId, path: PathBuf) -> Result<u64, String> {
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        self.sender
            .send_blocking(AnalysisRequest::Remove {
                file,
                path,
                sequence,
            })
            .map_err(|error| error.to_string())?;
        Ok(sequence)
    }

    pub fn completions(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<Vec<WorkspaceCompletion>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::Completion {
            file,
            offset,
            revision,
            reply,
        });
        receiver
    }

    pub fn hover(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<Option<WorkspaceHover>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::Hover {
            file,
            offset,
            revision,
            reply,
        });
        receiver
    }

    pub fn inlay_hints(
        &self,
        file: FileId,
        range: Option<TextRange>,
        revision: u64,
    ) -> async_channel::Receiver<Result<Vec<WorkspaceInlayHint>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::InlayHints {
            file,
            range,
            revision,
            reply,
        });
        receiver
    }

    pub fn definition(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<Option<DefinitionTarget>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::Definition {
            file,
            offset,
            revision,
            reply,
        });
        receiver
    }

    #[allow(dead_code)]
    pub fn format(
        &self,
        file: FileId,
        revision: u64,
    ) -> async_channel::Receiver<Result<String, String>> {
        self.format_with_options(file, revision, None)
    }

    pub fn format_with_options(
        &self,
        file: FileId,
        revision: u64,
        sv_options: Option<SvFormatOptions>,
    ) -> async_channel::Receiver<Result<String, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::Format {
            file,
            revision,
            sv_options,
            reply,
        });
        receiver
    }

    pub fn code_actions_in_range(
        &self,
        file: FileId,
        range: TextRange,
        revision: u64,
    ) -> async_channel::Receiver<Result<Vec<WorkspaceCodeAction>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::CodeActions {
            file,
            range,
            revision,
            reply,
        });
        receiver
    }

    pub fn document_highlights(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<Vec<TextRange>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self
            .sender
            .send_blocking(AnalysisRequest::DocumentHighlights {
                file,
                offset,
                revision,
                reply,
            });
        receiver
    }

    pub fn references(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<Option<ReferencesResult>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::References {
            file,
            offset,
            revision,
            reply,
        });
        receiver
    }

    pub fn prepare_rename(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<RenameTarget, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::PrepareRename {
            file,
            offset,
            revision,
            reply,
        });
        receiver
    }

    pub fn rename(
        &self,
        file: FileId,
        offset: TextSize,
        new_name: String,
        revision: u64,
    ) -> async_channel::Receiver<Result<Vec<WorkspaceTextEdit>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::Rename {
            file,
            offset,
            new_name,
            revision,
            reply,
        });
        receiver
    }

    pub fn translate_preview(
        &self,
        file: FileId,
        revision: u64,
        param_overrides: HashMap<String, Vec<(String, String)>>,
    ) -> async_channel::Receiver<Result<SvPreviewOutput, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self
            .sender
            .send_blocking(AnalysisRequest::TranslatePreview {
                file,
                revision,
                param_overrides,
                reply,
            });
        receiver
    }
}

impl WorkerState {
    async fn run_async(mut self) {
        while let Ok(request) = self.receiver.recv().await {
            self.handle_request(request);
        }
    }

    #[cfg(test)]
    fn run_blocking(mut self) {
        while let Ok(request) = self.receiver.recv_blocking() {
            self.handle_request(request);
        }
    }

    fn set_top_ports(&self, latest_top_ports: Option<TopPorts>) {
        if let Ok(mut current) = self.top_ports.lock()
            && *current != latest_top_ports
        {
            *current = latest_top_ports;
            self.top_ports_revision.fetch_add(1, Ordering::Release);
        }
    }

    fn handle_request(&mut self, request: AnalysisRequest) {
        match request {
            AnalysisRequest::Refresh {
                sequence: request_sequence,
            } => {
                let latest_diagnostics = self.workspace.diagnostics();
                let latest_hierarchy = self.workspace.design_hierarchy_with_resolved_widths();
                let latest_top_ports = self.workspace.top_ports();
                if let Ok(mut current) = self.diagnostics.lock() {
                    *current = latest_diagnostics.clone();
                }
                if let Ok(mut current) = self.hierarchy.lock() {
                    *current = latest_hierarchy.clone();
                }
                self.set_top_ports(latest_top_ports);
                let _ = self.events.try_send(AnalysisEvent {
                    generation: self.generation,
                    sequence: request_sequence,
                    diagnostics: latest_diagnostics,
                    hierarchy: latest_hierarchy,
                    error: None,
                });
            }
            AnalysisRequest::InitialRefresh {
                sequence: request_sequence,
                python_checker,
            } => {
                let latest_diagnostics = self.workspace.diagnostics();
                let latest_hierarchy = self.workspace.design_hierarchy_with_resolved_widths();
                let latest_top_ports = self.workspace.top_ports();
                if let Ok(mut current) = self.diagnostics.lock() {
                    *current = latest_diagnostics.clone();
                }
                if let Ok(mut current) = self.hierarchy.lock() {
                    *current = latest_hierarchy.clone();
                }
                self.set_top_ports(latest_top_ports);
                let _ = self.events.try_send(AnalysisEvent {
                    generation: self.generation,
                    sequence: request_sequence,
                    diagnostics: latest_diagnostics,
                    hierarchy: latest_hierarchy.clone(),
                    error: None,
                });
                if let Some(checker) = python_checker {
                    self.workspace.set_python_checker_boxed(checker);
                    if self
                        .workspace
                        .files()
                        .any(|file| file.language == Language::Python)
                    {
                        let latest_diagnostics = self.workspace.diagnostics();
                        if let Ok(mut current) = self.diagnostics.lock() {
                            *current = latest_diagnostics.clone();
                        }
                        let _ = self.events.try_send(AnalysisEvent {
                            generation: self.generation,
                            sequence: request_sequence,
                            diagnostics: latest_diagnostics,
                            hierarchy: latest_hierarchy,
                            error: None,
                        });
                    }
                }
            }
            AnalysisRequest::Update {
                file,
                path,
                text,
                role,
                revision,
                sequence: request_sequence,
            } => {
                if revision <= self.revisions.get(&file).copied().unwrap_or_default() {
                    return;
                }
                let result = self.workspace.upsert_file(path, text, role).map(|updated| {
                    if updated == file {
                        self.revisions.insert(file, revision);
                        Ok(())
                    } else {
                        Err(format!(
                            "workspace changed file identity from {file:?} to {updated:?}"
                        ))
                    }
                });
                let error = match result {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error),
                    Err(error) => Some(error.to_string()),
                };
                let latest_diagnostics = self.workspace.diagnostics();
                let latest_hierarchy = self.workspace.design_hierarchy_with_resolved_widths();
                let latest_top_ports = self.workspace.top_ports();
                if let Ok(mut current) = self.diagnostics.lock() {
                    *current = latest_diagnostics.clone();
                }
                if let Ok(mut current) = self.hierarchy.lock() {
                    *current = latest_hierarchy.clone();
                }
                self.set_top_ports(latest_top_ports);
                let _ = self.events.try_send(AnalysisEvent {
                    generation: self.generation,
                    sequence: request_sequence,
                    diagnostics: latest_diagnostics,
                    hierarchy: latest_hierarchy,
                    error,
                });
            }
            AnalysisRequest::Remove {
                file,
                path,
                sequence: request_sequence,
            } => {
                self.workspace.remove_file(&path);
                self.revisions.remove(&file);
                let latest_diagnostics = self.workspace.diagnostics();
                let latest_hierarchy = self.workspace.design_hierarchy_with_resolved_widths();
                let latest_top_ports = self.workspace.top_ports();
                self.set_top_ports(latest_top_ports);
                if let Ok(mut current) = self.diagnostics.lock() {
                    *current = latest_diagnostics.clone();
                }
                if let Ok(mut current) = self.hierarchy.lock() {
                    *current = latest_hierarchy.clone();
                }
                let _ = self.events.try_send(AnalysisEvent {
                    generation: self.generation,
                    sequence: request_sequence,
                    diagnostics: latest_diagnostics,
                    hierarchy: latest_hierarchy,
                    error: None,
                });
            }
            AnalysisRequest::Completion {
                file,
                offset,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.completions(file, offset);
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::Hover {
                file,
                offset,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.hover(file, offset);
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::InlayHints {
                file,
                range,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.inlay_hints(file, range);
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::Definition {
                file,
                offset,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let origin_range = self
                    .workspace
                    .occurrence_at(file, offset)
                    .map(|occurrence| occurrence.range);
                let result = self
                    .workspace
                    .definition(file, offset)
                    .and_then(|definition| {
                        self.workspace
                            .file(definition.file)
                            .map(|target| DefinitionTarget {
                                path: target.path.clone(),
                                text: target.text.clone(),
                                range: definition.range,
                                origin_range,
                            })
                    });
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::Format {
                file,
                revision,
                sv_options,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.format_with_options(file, sv_options);
                let _ = reply.try_send(result);
            }
            AnalysisRequest::CodeActions {
                file,
                range,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.code_actions(file, range);
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::DocumentHighlights {
                file,
                offset,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self
                    .workspace
                    .document_highlights(file, offset)
                    .into_iter()
                    .map(|occurrence| occurrence.range)
                    .collect();
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::References {
                file,
                offset,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = collect_references(&mut self.workspace, file, offset);
                let _ = reply.try_send(Ok(result));
            }
            AnalysisRequest::PrepareRename {
                file,
                offset,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.prepare_rename(file, offset);
                let _ = reply.try_send(result);
            }
            AnalysisRequest::Rename {
                file,
                offset,
                new_name,
                revision,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.rename(file, offset, &new_name);
                let _ = reply.try_send(result);
            }
            AnalysisRequest::TranslatePreview {
                file,
                revision,
                param_overrides,
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result =
                    translate_preview_for_file(&mut self.workspace, file, &param_overrides);
                let _ = reply.try_send(result);
            }
        }
    }
}

fn preview_diagnostic(diagnostic: &Diagnostic, line_index: &LineIndex) -> SvPreviewDiagnostic {
    let (line, column) = line_index.line_col(diagnostic.range.start());
    SvPreviewDiagnostic {
        code: diagnostic.code,
        message: diagnostic.message.clone(),
        line: line as u32,
        column: column as u32,
    }
}

fn translate_preview_for_file(
    workspace: &mut Workspace,
    file: FileId,
    param_overrides: &HashMap<String, Vec<(String, String)>>,
) -> Result<SvPreviewOutput, String> {
    let (target_text, language, role) = {
        let Some(target) = workspace.file(file) else {
            return Err("File not found in workspace.".to_owned());
        };
        (target.text.clone(), target.language, target.role)
    };
    if language != Language::Lucid {
        return Err("SystemVerilog preview is only available for Lucid (.luc) files.".to_owned());
    }
    if matches!(
        role,
        FileRole::Extern | FileRole::IpStub | FileRole::Primitive
    ) {
        return Err(
            "Header-only extern or primitive Lucid stubs do not generate SystemVerilog.".to_owned(),
        );
    }

    let line_index = LineIndex::new(&target_text);
    let workspace_diagnostics = workspace.diagnostics();
    let file_errors: Vec<SvPreviewDiagnostic> = workspace_diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.file == file
                && diagnostic.severity == Severity::Error
                && matches!(
                    diagnostic.origin,
                    Origin::LucidSyntax | Origin::LucidSemantic | Origin::Translator
                )
        })
        .map(|diagnostic| preview_diagnostic(diagnostic, &line_index))
        .collect();
    if !file_errors.is_empty() {
        return Ok(SvPreviewOutput {
            modules: Vec::new(),
            diagnostics: file_errors,
        });
    }

    let Some(translation) = workspace.translate_file_preview(file, param_overrides) else {
        return Err("File not found in workspace.".to_owned());
    };
    let has_module_param_errors = translation
        .modules
        .iter()
        .any(|m| !m.param_errors.is_empty());
    let translation_errors: Vec<SvPreviewDiagnostic> = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.file == file && diagnostic.severity == Severity::Error)
        .map(|diagnostic| preview_diagnostic(diagnostic, &line_index))
        .collect();
    if !translation_errors.is_empty() && !has_module_param_errors {
        return Ok(SvPreviewOutput {
            modules: Vec::new(),
            diagnostics: translation_errors,
        });
    }

    let modules = translation
        .modules
        .into_iter()
        .map(|module| SvPreviewModule {
            lucid_name: module.lucid_name,
            sv_name: module.sv_name,
            sv_file_name: module.sv_file_name,
            text: module.text,
            monomorphized: module.monomorphized,
            inlined_params: module
                .inlined_params
                .into_iter()
                .map(|param| SvPreviewParam {
                    name: param.name,
                    default_expr: param.default_expr,
                    test_only: param.test_only,
                    constraint: param.constraint,
                })
                .collect(),
            param_errors: module.param_errors,
        })
        .collect();

    Ok(SvPreviewOutput {
        modules,
        diagnostics: Vec::new(),
    })
}

fn resolve_symbol_offset(
    workspace: &mut Workspace,
    file: FileId,
    offset: TextSize,
) -> Option<TextSize> {
    if workspace.occurrence_at(file, offset).is_some() {
        return Some(offset);
    }
    let previous = offset.checked_sub(TextSize::from(1))?;
    if workspace
        .occurrence_at(file, previous)
        .is_some_and(|occurrence| occurrence.range.end() == offset)
    {
        return Some(previous);
    }
    None
}

fn slice_range(text: &str, range: TextRange) -> Option<&str> {
    let start = usize::from(range.start());
    let end = usize::from(range.end());
    text.get(start..end)
}

fn floor_char_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn ceil_char_boundary(text: &str, mut offset: usize) -> usize {
    offset = offset.min(text.len());
    while offset < text.len() && !text.is_char_boundary(offset) {
        offset += 1;
    }
    offset
}

pub(crate) fn line_col_and_snippet(
    text: &str,
    range: TextRange,
) -> (usize, usize, String, Range<usize>) {
    let start = floor_char_boundary(text, usize::from(range.start()));
    let end = ceil_char_boundary(text, usize::from(range.end()).max(start));
    let before = &text[..start];
    let line = before.bytes().filter(|&byte| byte == b'\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    let column = text[line_start..start].chars().count() + 1;
    let raw_line_end = text[start..]
        .find('\n')
        .map_or(text.len(), |offset| start + offset);
    let line_text = text[line_start..raw_line_end].trim_end_matches('\r');
    let trimmed_leading = line_text.len() - line_text.trim_start().len();
    let snippet = line_text[trimmed_leading..].trim_end().to_owned();
    let rel_start = start
        .saturating_sub(line_start + trimmed_leading)
        .min(snippet.len());
    let rel_end = end
        .min(raw_line_end)
        .saturating_sub(line_start + trimmed_leading)
        .min(snippet.len());
    let hl_start = floor_char_boundary(&snippet, rel_start);
    let hl_end = ceil_char_boundary(&snippet, rel_end.max(hl_start));
    (line, column, snippet, hl_start..hl_end)
}

fn collect_references(
    workspace: &mut Workspace,
    file: FileId,
    offset: TextSize,
) -> Option<ReferencesResult> {
    let resolved = resolve_symbol_offset(workspace, file, offset)?;
    let target = workspace.occurrence_at(file, resolved)?;
    let symbol_name = workspace
        .file(file)
        .and_then(|source| slice_range(&source.text, target.range))
        .unwrap_or_default()
        .to_owned();
    let mut seen = HashSet::new();
    let references = workspace
        .references(file, resolved)
        .into_iter()
        .filter(|occurrence| seen.insert((occurrence.file, occurrence.range)))
        .filter_map(|occurrence| {
            let source = workspace.file(occurrence.file)?;
            let (line, column, snippet, snippet_highlight) =
                line_col_and_snippet(&source.text, occurrence.range);
            Some(SymbolReference {
                file: occurrence.file,
                path: source.path.clone(),
                range: occurrence.range,
                line,
                column,
                snippet,
                snippet_highlight,
                decl: occurrence.decl,
            })
        })
        .collect::<Vec<_>>();
    if references.is_empty() {
        return None;
    }
    Some(ReferencesResult {
        symbol_name,
        references,
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, path::PathBuf};

    use alchitry_project::{FileRole, Workspace};
    use text_size::TextSize;

    use super::AnalysisController;

    fn analysis_fixture() -> (
        AnalysisController,
        alchitry_diagnostics::FileId,
        &'static str,
    ) {
        let text = "module top () {\n    sig ready\n    always { ready = ready + 1 }\n}\n";
        let mut workspace = Workspace::new();
        let file = workspace
            .upsert_file("top.luc", text, FileRole::Source)
            .unwrap();
        let controller = AnalysisController::new(workspace, [file], Vec::new(), None);
        (controller, file, text)
    }

    #[test]
    fn worker_answers_completions_and_definition_queries() {
        let (controller, file, text) = analysis_fixture();
        let offset = text.find("ready =").unwrap() + 3;

        let completions = controller
            .completions(file, TextSize::from(offset as u32), 0)
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(
            completions
                .iter()
                .any(|completion| completion.label == "ready")
        );

        let definition = controller
            .definition(file, TextSize::from(offset as u32), 0)
            .recv_blocking()
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(definition.path, PathBuf::from("top.luc"));
        assert_eq!(
            &definition.text[u32::from(definition.range.start()) as usize
                ..u32::from(definition.range.end()) as usize],
            "ready"
        );

        let highlights = controller
            .document_highlights(file, TextSize::from(offset as u32), 0)
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert_eq!(highlights.len(), 3);
        assert!(highlights.iter().all(|range| {
            &text[usize::from(range.start())..usize::from(range.end())] == "ready"
        }));
    }

    #[test]
    fn worker_emits_diagnostics_on_document_update_and_refresh() {
        let (mut controller, file, text) = analysis_fixture();
        let events = controller.take_events().unwrap();

        let sequence = controller
            .update_document(
                file,
                "top.luc".into(),
                format!("{text}// changed\n"),
                FileRole::Source,
                1,
            )
            .unwrap();
        let event = events.recv_blocking().unwrap();
        assert_eq!(event.generation, controller.generation());
        assert_eq!(event.sequence, sequence);

        let refresh_sequence = controller.refresh_diagnostics().unwrap();
        assert_eq!(refresh_sequence, sequence + 1);
        let refresh_event = events.recv_blocking().unwrap();
        assert_eq!(refresh_event.sequence, refresh_sequence);
    }

    #[test]
    fn worker_rejects_queries_for_stale_document_revision() {
        let (controller, file, text) = analysis_fixture();
        let offset = text.find("ready =").unwrap() + 3;

        controller
            .update_document(
                file,
                "top.luc".into(),
                format!("{text}// changed\n"),
                FileRole::Source,
                1,
            )
            .unwrap();

        assert!(
            controller
                .completions(file, TextSize::from(offset as u32), 0)
                .recv_blocking()
                .is_err()
        );
        assert!(
            controller
                .completions(file, TextSize::from(offset as u32), 1)
                .recv_blocking()
                .unwrap()
                .is_ok()
        );
    }

    #[test]
    fn worker_initial_refresh_emits_fast_diagnostics_then_python_diagnostics() {
        use alchitry_diagnostics::{Diagnostic, Origin, Severity};
        use alchitry_project::{PythonChecker, PythonSource};
        use text_size::TextRange;

        struct StubPythonChecker;
        impl PythonChecker for StubPythonChecker {
            fn check(&mut self, files: &[PythonSource]) -> Vec<Diagnostic> {
                files
                    .iter()
                    .map(|file| Diagnostic {
                        severity: Severity::Warning,
                        code: "PYSTUB",
                        message: "stub python warning".to_owned(),
                        file: file.id,
                        range: TextRange::empty(TextSize::from(0)),
                        labels: Vec::new(),
                        notes: Vec::new(),
                        origin: Origin::Project,
                    })
                    .collect()
            }
        }

        let mut workspace = Workspace::new_empty();
        let lucid = workspace
            .upsert_file("top.luc", "module top () { always {} }\n", FileRole::Source)
            .unwrap();
        let py = workspace
            .upsert_file(
                "tests/test_top.py",
                "def helper():\n    pass\n",
                FileRole::Test,
            )
            .unwrap();
        let mut controller = AnalysisController::new(workspace, [lucid, py], Vec::new(), None);
        let events = controller.take_events().unwrap();

        let sequence = controller
            .refresh_initial(Some(Box::new(StubPythonChecker)))
            .unwrap();
        let first = events.recv_blocking().unwrap();
        assert_eq!(first.sequence, sequence);
        assert!(first.diagnostics.iter().all(|diag| diag.code != "PYSTUB"));

        let second = events.recv_blocking().unwrap();
        assert_eq!(second.sequence, sequence);
        assert!(second.diagnostics.iter().any(|diag| diag.code == "PYSTUB"));
    }

    #[test]
    fn worker_updates_design_hierarchy_on_document_edit() {
        let mut workspace = Workspace::new_empty();
        let top = workspace
            .upsert_file(
                "top.luc",
                "module top () {\n    always {}\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let sub = workspace
            .upsert_file(
                "sub.luc",
                "module sub () {\n    always {}\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let mut controller = AnalysisController::new(workspace, [top, sub], Vec::new(), None);
        let events = controller.take_events().unwrap();

        let initial = controller.hierarchy();
        assert_eq!(initial.root.as_ref().unwrap().children.len(), 0);
        assert_eq!(initial.unreferenced.len(), 1);
        assert_eq!(initial.unreferenced[0].module_name, "sub");

        controller
            .update_document(
                top,
                "top.luc".into(),
                "module top () {\n    sub u_sub\n    always {}\n}\n".to_owned(),
                FileRole::Source,
                1,
            )
            .unwrap();
        let event = events.recv_blocking().unwrap();
        let root = event.hierarchy.root.expect("updated hierarchy root");
        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].instance_name, "u_sub");
        assert_eq!(root.children[0].module_name, "sub");
        assert!(event.hierarchy.unreferenced.is_empty());
    }

    #[test]
    fn worker_translates_lucid_file_and_updates_on_edit() {
        let mut workspace = Workspace::new_empty();
        let initial = "module blink (input clk, output led[8]) {\n    always {\n        led = 8hAA\n    }\n}\n";
        let file = workspace
            .upsert_file("source/blink.luc", initial, FileRole::Source)
            .unwrap();
        let controller = AnalysisController::new(workspace, [file], Vec::new(), None);

        let preview = controller
            .translate_preview(file, 0, HashMap::new())
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(preview.diagnostics.is_empty());
        assert_eq!(preview.modules.len(), 1);
        assert_eq!(preview.modules[0].lucid_name, "blink");
        assert!(preview.modules[0].text.contains("module blink"));
        assert!(
            preview.modules[0].text.contains("8'hAA")
                || preview.modules[0].text.contains("8'b10101010"),
            "unexpected SV output:\n{}",
            preview.modules[0].text
        );

        let updated = "module blink (input clk, output led[8]) {\n    always {\n        led = 8h55\n    }\n}\n";
        controller
            .update_document(
                file,
                "source/blink.luc".into(),
                updated.into(),
                FileRole::Source,
                1,
            )
            .unwrap();

        // Stale revision 0 should be dropped.
        assert!(
            controller
                .translate_preview(file, 0, HashMap::new())
                .recv_blocking()
                .is_err()
        );

        let preview = controller
            .translate_preview(file, 1, HashMap::new())
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(preview.diagnostics.is_empty());
        assert_eq!(preview.modules.len(), 1);
        assert!(
            preview.modules[0].text.contains("8'h55")
                || preview.modules[0].text.contains("8'b01010101"),
            "unexpected updated SV output:\n{}",
            preview.modules[0].text
        );
    }

    #[test]
    fn worker_translates_multiple_modules_and_globals_in_source_order() {
        let mut workspace = Workspace::new_empty();
        let source = "\
global Config {
    const WIDTH = 8
}

module second_mod (input a, output b) {
    always { b = a }
}

module first_mod (input x, output y) {
    always { y = ~x }
}
";
        let file = workspace
            .upsert_file("source/multi.luc", source, FileRole::Source)
            .unwrap();
        let controller = AnalysisController::new(workspace, [file], Vec::new(), None);

        let preview = controller
            .translate_preview(file, 0, HashMap::new())
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(preview.diagnostics.is_empty());
        let names: Vec<&str> = preview
            .modules
            .iter()
            .map(|module| module.lucid_name.as_str())
            .collect();
        assert_eq!(names, vec!["second_mod", "first_mod", "lucid_globals"]);
        assert!(preview.modules[2].text.contains("package lucid_globals"));
    }

    #[test]
    fn worker_translate_preview_reports_lucid_errors_and_rejects_non_lucid() {
        let mut workspace = Workspace::new_empty();
        let bad_lucid = workspace
            .upsert_file(
                "source/broken.luc",
                "module broken (input clk, output led) {\n    always {\n        led = undefined_sig\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let sv_file = workspace
            .upsert_file(
                "source/raw.sv",
                "module raw(); endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        let controller = AnalysisController::new(workspace, [bad_lucid, sv_file], Vec::new(), None);

        let preview = controller
            .translate_preview(bad_lucid, 0, HashMap::new())
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(preview.modules.is_empty());
        assert!(!preview.diagnostics.is_empty());
        assert_eq!(preview.diagnostics[0].line, 3);

        let non_lucid = controller
            .translate_preview(sv_file, 0, HashMap::new())
            .recv_blocking()
            .unwrap();
        assert!(non_lucid.is_err());
    }

    #[test]
    fn worker_answers_cross_file_references_with_snippets() {
        let child_text = "module child (\n    input din,\n    output dout\n) {\n    always {\n        dout = din\n    }\n}\n";
        let top_text = "module top (input clk, output led) {\n    child inst (.din(clk))\n    always {\n        led = inst.dout\n    }\n}\n";

        let mut workspace = Workspace::new_empty();
        let child_file = workspace
            .upsert_file("source/child.luc", child_text, FileRole::Source)
            .unwrap();
        let top_file = workspace
            .upsert_file("source/top.luc", top_text, FileRole::Source)
            .unwrap();
        let controller =
            AnalysisController::new(workspace, [child_file, top_file], Vec::new(), None);

        // Cross-file references on port `dout`, including cursor right at the end of `dout`.
        let dout_end = top_text.find("inst.dout").unwrap() + "inst.dout".len();
        let refs = controller
            .references(top_file, TextSize::from(dout_end as u32), 0)
            .recv_blocking()
            .unwrap()
            .unwrap()
            .expect("should find references for dout");
        assert_eq!(refs.symbol_name, "dout");
        assert_eq!(refs.references.len(), 3);
        assert!(
            refs.references
                .iter()
                .any(|r| r.file == child_file && r.decl && r.line == 3)
        );
        assert!(refs.references.iter().any(|r| {
            r.file == top_file
                && !r.decl
                && r.line == 4
                && &r.snippet[r.snippet_highlight.clone()] == "dout"
        }));

        // Cursor on whitespace returns None.
        let empty = controller
            .references(child_file, TextSize::from(0), 0)
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(empty.is_none());
    }

    #[test]
    fn worker_top_ports_revision_tracks_only_port_changes() {
        let initial_top = "module alchitry_top (input clk, output led) {\n    always {\n        led = clk\n    }\n}\n";
        let mut workspace = Workspace::new_empty();
        let top_file = workspace
            .upsert_file("source/alchitry_top.luc", initial_top, FileRole::Source)
            .unwrap();
        workspace.set_top(Some("alchitry_top".to_owned()));
        let initial_ports = workspace.top_ports();
        assert!(
            initial_ports.is_some(),
            "test workspace must resolve top-level ports"
        );
        let mut controller =
            AnalysisController::new(workspace, [top_file], Vec::new(), initial_ports);
        let events = controller.take_events().unwrap();

        let rev0 = controller.top_ports_revision();

        // Body-only edit that preserves top-level ports must not bump top_ports_revision.
        let body_edit = "module alchitry_top (input clk, output led) {\n    always {\n        led = ~clk\n    }\n}\n";
        controller
            .update_document(
                top_file,
                PathBuf::from("source/alchitry_top.luc"),
                body_edit.to_owned(),
                FileRole::Source,
                1,
            )
            .unwrap();
        let _ = events.recv_blocking().unwrap();
        assert_eq!(
            controller.top_ports_revision(),
            rev0,
            "non-port edit must not bump top_ports_revision"
        );

        // Adding a top-level port must bump top_ports_revision.
        let port_edit = "module alchitry_top (input clk, output led, output extra) {\n    always {\n        led = ~clk\n        extra = 1b0\n    }\n}\n";
        controller
            .update_document(
                top_file,
                PathBuf::from("source/alchitry_top.luc"),
                port_edit.to_owned(),
                FileRole::Source,
                2,
            )
            .unwrap();
        let _ = events.recv_blocking().unwrap();
        assert!(
            controller.top_ports_revision() > rev0,
            "changing top-level ports must bump top_ports_revision"
        );
    }
}
