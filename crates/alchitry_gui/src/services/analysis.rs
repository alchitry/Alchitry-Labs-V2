#[cfg(test)]
use std::thread;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use alchitry_diagnostics::{Diagnostic, FileId};
use alchitry_project::{
    DesignHierarchy, FileRole, Language, PythonChecker, RenameTarget, Workspace,
    WorkspaceCodeAction, WorkspaceCompletion, WorkspaceHover,
};
use gpui_kit::BackgroundExecutor;
use text_size::{TextRange, TextSize};

pub(crate) type WorkspaceTextEdit = (FileId, TextRange, String);

pub(crate) struct AnalysisController {
    sender: async_channel::Sender<AnalysisRequest>,
    events: Option<async_channel::Receiver<AnalysisEvent>>,
    diagnostics: Arc<Mutex<Vec<Diagnostic>>>,
    hierarchy: Arc<Mutex<DesignHierarchy>>,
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
    Definition {
        file: FileId,
        offset: TextSize,
        revision: u64,
        reply: async_channel::Sender<Result<Option<DefinitionTarget>, String>>,
    },
    Format {
        file: FileId,
        revision: u64,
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
    ) -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = async_channel::unbounded();
        let (event_sender, events) = async_channel::unbounded();
        let diagnostics = Arc::new(Mutex::new(initial_diagnostics));
        let worker_diagnostics = diagnostics.clone();
        let hierarchy = Arc::new(Mutex::new(workspace.design_hierarchy()));
        let worker_hierarchy = hierarchy.clone();
        let sequence = Arc::new(AtomicU64::new(0));
        let revisions = files.into_iter().map(|file| (file, 0)).collect();
        let pending_worker = Some(WorkerState {
            workspace,
            revisions,
            receiver,
            events: event_sender,
            diagnostics: worker_diagnostics,
            hierarchy: worker_hierarchy,
            generation,
        });
        Self {
            sender,
            events: Some(events),
            diagnostics,
            hierarchy,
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
    ) -> Self {
        let mut controller = Self::new_deferred(workspace, files, initial_diagnostics);
        controller.start_background_thread();
        controller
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
            .send(AnalysisRequest::Remove {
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

    pub fn format(
        &self,
        file: FileId,
        revision: u64,
    ) -> async_channel::Receiver<Result<String, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send_blocking(AnalysisRequest::Format {
            file,
            revision,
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

    fn handle_request(&mut self, request: AnalysisRequest) {
        match request {
            AnalysisRequest::Refresh {
                sequence: request_sequence,
            } => {
                let latest_diagnostics = self.workspace.diagnostics();
                let latest_hierarchy = self.workspace.design_hierarchy();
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
            AnalysisRequest::InitialRefresh {
                sequence: request_sequence,
                python_checker,
            } => {
                let latest_diagnostics = self.workspace.diagnostics();
                let latest_hierarchy = self.workspace.design_hierarchy();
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
                let latest_hierarchy = self.workspace.design_hierarchy();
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
                    error,
                });
            }
            AnalysisRequest::Remove {
                file,
                path,
                sequence: request_sequence,
            } => {
                workspace.remove_file(&path);
                revisions.remove(&file);
                let latest_diagnostics = workspace.diagnostics();
                if let Ok(mut current) = diagnostics.lock() {
                    *current = latest_diagnostics.clone();
                }
                let _ = events.send_blocking(AnalysisEvent {
                    generation,
                    sequence: request_sequence,
                    diagnostics: latest_diagnostics,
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
                reply,
            } => {
                if self.revisions.get(&file).copied().unwrap_or_default() != revision {
                    return;
                }
                let result = self.workspace.format(file);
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
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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
        let controller = AnalysisController::new(workspace, [file], Vec::new());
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
        let mut controller = AnalysisController::new(workspace, [lucid, py], Vec::new());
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

        let mut controller = AnalysisController::new(workspace, [top, sub], Vec::new());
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
}
