use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

use alchitry_diagnostics::{Diagnostic, FileId, LineIndex, Origin, Severity};
use alchitry_project::{
    FileRole, Language, PythonChecker, Workspace, WorkspaceCompletion, WorkspaceHover,
};
use text_size::{TextRange, TextSize};

pub(crate) struct AnalysisController {
    sender: mpsc::Sender<AnalysisRequest>,
    events: Option<async_channel::Receiver<AnalysisEvent>>,
    diagnostics: Arc<Mutex<Vec<Diagnostic>>>,
    generation: u64,
    sequence: Arc<AtomicU64>,
}

#[derive(Clone, Debug)]
#[cfg_attr(test, allow(dead_code))]
pub(crate) struct AnalysisEvent {
    pub generation: u64,
    pub sequence: u64,
    pub diagnostics: Vec<Diagnostic>,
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
pub(crate) struct SvPreviewModule {
    pub lucid_name: String,
    pub sv_name: String,
    pub sv_file_name: String,
    pub text: String,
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
    TranslatePreview {
        file: FileId,
        revision: u64,
        reply: async_channel::Sender<Result<SvPreviewOutput, String>>,
    },
}

impl AnalysisController {
    pub fn new(
        workspace: Workspace,
        files: impl IntoIterator<Item = FileId>,
        initial_diagnostics: Vec<Diagnostic>,
    ) -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        let (event_sender, events) = async_channel::unbounded();
        let diagnostics = Arc::new(Mutex::new(initial_diagnostics));
        let worker_diagnostics = diagnostics.clone();
        let sequence = Arc::new(AtomicU64::new(0));
        let revisions = files.into_iter().map(|file| (file, 0)).collect();
        thread::Builder::new()
            .name("alchitry-workspace-analysis".to_owned())
            .spawn(move || {
                run_worker(
                    workspace,
                    revisions,
                    receiver,
                    event_sender,
                    worker_diagnostics,
                    generation,
                );
            })
            .expect("start workspace analysis worker");
        Self {
            sender,
            events: Some(events),
            diagnostics,
            generation,
            sequence,
        }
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

    pub fn refresh_diagnostics(&self) -> Result<u64, String> {
        let sequence = self.sequence.fetch_add(1, Ordering::AcqRel) + 1;
        self.sender
            .send(AnalysisRequest::Refresh { sequence })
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
            .send(AnalysisRequest::InitialRefresh {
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
            .send(AnalysisRequest::Update {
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

    pub fn completions(
        &self,
        file: FileId,
        offset: TextSize,
        revision: u64,
    ) -> async_channel::Receiver<Result<Vec<WorkspaceCompletion>, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send(AnalysisRequest::Completion {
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
        let _ = self.sender.send(AnalysisRequest::Hover {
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
        let _ = self.sender.send(AnalysisRequest::Definition {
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
        let _ = self.sender.send(AnalysisRequest::Format {
            file,
            revision,
            reply,
        });
        receiver
    }

    pub fn translate_preview(
        &self,
        file: FileId,
        revision: u64,
    ) -> async_channel::Receiver<Result<SvPreviewOutput, String>> {
        let (reply, receiver) = async_channel::bounded(1);
        let _ = self.sender.send(AnalysisRequest::TranslatePreview {
            file,
            revision,
            reply,
        });
        receiver
    }
}

fn run_worker(
    mut workspace: Workspace,
    mut revisions: HashMap<FileId, u64>,
    receiver: mpsc::Receiver<AnalysisRequest>,
    events: async_channel::Sender<AnalysisEvent>,
    diagnostics: Arc<Mutex<Vec<Diagnostic>>>,
    generation: u64,
) {
    while let Ok(request) = receiver.recv() {
        match request {
            AnalysisRequest::Refresh {
                sequence: request_sequence,
            } => {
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
            AnalysisRequest::InitialRefresh {
                sequence: request_sequence,
                python_checker,
            } => {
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
                if let Some(checker) = python_checker {
                    workspace.set_python_checker_boxed(checker);
                    if workspace
                        .files()
                        .any(|file| file.language == Language::Python)
                    {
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
                if revision <= revisions.get(&file).copied().unwrap_or_default() {
                    continue;
                }
                let result = workspace.upsert_file(path, text, role).map(|updated| {
                    if updated == file {
                        revisions.insert(file, revision);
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
                let latest_diagnostics = workspace.diagnostics();
                if let Ok(mut current) = diagnostics.lock() {
                    *current = latest_diagnostics.clone();
                }
                let _ = events.send_blocking(AnalysisEvent {
                    generation,
                    sequence: request_sequence,
                    diagnostics: latest_diagnostics,
                    error,
                });
            }
            AnalysisRequest::Completion {
                file,
                offset,
                revision,
                reply,
            } => {
                if revisions.get(&file).copied().unwrap_or_default() != revision {
                    continue;
                }
                let result = workspace.completions(file, offset);
                let _ = reply.send_blocking(Ok(result));
            }
            AnalysisRequest::Hover {
                file,
                offset,
                revision,
                reply,
            } => {
                if revisions.get(&file).copied().unwrap_or_default() != revision {
                    continue;
                }
                let result = workspace.hover(file, offset);
                let _ = reply.send_blocking(Ok(result));
            }
            AnalysisRequest::Definition {
                file,
                offset,
                revision,
                reply,
            } => {
                if revisions.get(&file).copied().unwrap_or_default() != revision {
                    continue;
                }
                let origin_range = workspace
                    .occurrence_at(file, offset)
                    .map(|occurrence| occurrence.range);
                let result = workspace.definition(file, offset).and_then(|definition| {
                    workspace
                        .file(definition.file)
                        .map(|target| DefinitionTarget {
                            path: target.path.clone(),
                            text: target.text.clone(),
                            range: definition.range,
                            origin_range,
                        })
                });
                let _ = reply.send_blocking(Ok(result));
            }
            AnalysisRequest::Format {
                file,
                revision,
                reply,
            } => {
                if revisions.get(&file).copied().unwrap_or_default() != revision {
                    continue;
                }
                let result = workspace.format(file);
                let _ = reply.send_blocking(result);
            }
            AnalysisRequest::TranslatePreview {
                file,
                revision,
                reply,
            } => {
                if revisions.get(&file).copied().unwrap_or_default() != revision {
                    continue;
                }
                let result = translate_preview_for_file(&mut workspace, file);
                let _ = reply.send_blocking(result);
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
) -> Result<SvPreviewOutput, String> {
    let (target_path, target_text, language, role) = {
        let Some(target) = workspace.file(file) else {
            return Err("File not found in workspace.".to_owned());
        };
        (
            target.path.display().to_string(),
            target.text.clone(),
            target.language,
            target.role,
        )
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

    let parsed = lucid_syntax::parse(&target_text);
    let mut declared_modules = Vec::new();
    let mut has_globals = false;
    for item in parsed.tree().items() {
        match item {
            lucid_syntax::ast::Item::Module(module) => {
                if let Some(name) = module.name() {
                    declared_modules.push(name.text());
                }
            }
            lucid_syntax::ast::Item::Global(_) => {
                has_globals = true;
            }
        }
    }

    let translation = workspace.translate();
    let translation_errors: Vec<SvPreviewDiagnostic> = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.file == file && diagnostic.severity == Severity::Error)
        .map(|diagnostic| preview_diagnostic(diagnostic, &line_index))
        .collect();
    if !translation_errors.is_empty() {
        return Ok(SvPreviewOutput {
            modules: Vec::new(),
            diagnostics: translation_errors,
        });
    }

    let sv_files_by_name: HashMap<&str, &str> = translation
        .files
        .iter()
        .map(|sv_file| (sv_file.name.as_str(), sv_file.text.as_str()))
        .collect();

    let mut modules: Vec<SvPreviewModule> = translation
        .name_map
        .modules
        .iter()
        .filter(|entry| entry.lucid_file == target_path)
        .filter_map(|entry| {
            let text = sv_files_by_name.get(entry.sv_file.as_str())?;
            Some(SvPreviewModule {
                lucid_name: entry.lucid_module.clone(),
                sv_name: entry.sv_module.clone(),
                sv_file_name: entry.sv_file.clone(),
                text: (*text).to_owned(),
            })
        })
        .collect();

    modules.sort_by_key(|module| {
        declared_modules
            .iter()
            .position(|name| name == &module.lucid_name)
            .unwrap_or(usize::MAX)
    });

    if has_globals && let Some(text) = sv_files_by_name.get("lucid_globals.sv") {
        modules.push(SvPreviewModule {
            lucid_name: "lucid_globals".to_owned(),
            sv_name: "lucid_globals".to_owned(),
            sv_file_name: "lucid_globals.sv".to_owned(),
            text: (*text).to_owned(),
        });
    }

    Ok(SvPreviewOutput {
        modules,
        diagnostics: Vec::new(),
    })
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
    fn worker_translates_lucid_file_and_updates_on_edit() {
        let mut workspace = Workspace::new_empty();
        let initial = "module blink (input clk, output led[8]) {\n    always {\n        led = 8hAA\n    }\n}\n";
        let file = workspace
            .upsert_file("source/blink.luc", initial, FileRole::Source)
            .unwrap();
        let controller = AnalysisController::new(workspace, [file], Vec::new());

        let preview = controller
            .translate_preview(file, 0)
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
                .translate_preview(file, 0)
                .recv_blocking()
                .is_err()
        );

        let preview = controller
            .translate_preview(file, 1)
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
        let controller = AnalysisController::new(workspace, [file], Vec::new());

        let preview = controller
            .translate_preview(file, 0)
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
        let controller = AnalysisController::new(workspace, [bad_lucid, sv_file], Vec::new());

        let preview = controller
            .translate_preview(bad_lucid, 0)
            .recv_blocking()
            .unwrap()
            .unwrap();
        assert!(preview.modules.is_empty());
        assert!(!preview.diagnostics.is_empty());
        assert_eq!(preview.diagnostics[0].line, 3);

        let non_lucid = controller
            .translate_preview(sv_file, 0)
            .recv_blocking()
            .unwrap();
        assert!(non_lucid.is_err());
    }
}
