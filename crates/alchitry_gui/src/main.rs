mod analysis;
mod document;
mod jobs;
mod language;
mod project;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use alchitry_diagnostics::FileId;
use alchitry_library::{Template, list_templates};
use alchitry_project::{Language, NewFileKind, create_project_file, save_project_as};
use document::DocumentStore;
use gpui_kit::{
    base::StyledExt,
    component::{
        TitleBar,
        button::{Button, ButtonVariants},
        dock::{BasePanel, DockArea, DockLayout, DockSkin, Panel, PanelEvent, panel_handle},
        input::{Editor, EditorState, Input, InputEvent, InputState, TabSize},
        menu::DropdownMenu,
        Sizable,
    },
    *,
};
use jobs::{JobControl, JobEvent, JobHandle};
use language::{WorkspaceLanguageProvider, highlighter_factory, show_document_handler};
use project::{DocumentOverlay, ProjectSession};
use rfd::{FileDialog, MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

const WORKSPACE_CONTEXT: &str = "AlchitryWorkspace";

actions!(
    alchitry_gui,
    [
        OpenProject,
        NewProject,
        SaveFiles,
        SaveProjectCopy,
        NewLucidFile,
        NewSystemVerilogFile,
        NewAcfFile,
        NewPythonTestbench,
        BuildProject,
        RunSimulation,
        CancelJob
    ]
);

#[derive(Clone)]
struct SharedWorkspace {
    session: Rc<RefCell<Option<ProjectSession>>>,
    documents: Rc<RefCell<DocumentStore>>,
    active_file: Rc<RefCell<Option<FileId>>>,
    generation: Rc<Cell<u64>>,
    status: Rc<RefCell<String>>,
    job_output: Rc<RefCell<Vec<String>>>,
}

struct WorkspaceShell {
    dock_area: Entity<DockArea>,
    _dock_skin: Rc<DockSkin>,
    project_panel: Entity<ProjectPanel>,
    editor_panel: Entity<EditorPanel>,
    summary_panel: Entity<ProjectSummaryPanel>,
    output_panel: Entity<OutputPanel>,
    shared: SharedWorkspace,
    templates: Vec<Template>,
    selected_template: usize,
    selected_board: usize,
    name_input: Entity<InputState>,
    destination_parent: Option<PathBuf>,
    show_create_project: bool,
    template_error: Option<String>,
    _editor_subscription: Subscription,
    active_job: Option<JobControl>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SplitOrientation {
    Horizontal,
    Vertical,
}

impl WorkspaceShell {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (templates, template_error) = match list_templates() {
            Ok(templates) => (templates, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let shared = SharedWorkspace {
            session: Rc::new(RefCell::new(None)),
            documents: Rc::new(RefCell::new(DocumentStore::default())),
            active_file: Rc::new(RefCell::new(None)),
            generation: Rc::new(Cell::new(0)),
            status: Rc::new(RefCell::new("Ready".to_owned())),
            job_output: Rc::new(RefCell::new(Vec::new())),
        };
        let editor_panel = cx.new(|cx| EditorPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
            editors: HashMap::new(),
            subscriptions: HashMap::new(),
            open_tabs: Vec::new(),
            split: None,
        });
        let project_panel = cx.new(|cx| ProjectPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
            editor_panel: editor_panel.clone(),
        });
        let summary_panel = cx.new(|cx| ProjectSummaryPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
        });
        let output_panel = cx.new(|cx| OutputPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
        });
        let editor_subscription =
            cx.subscribe(&editor_panel, |this, _, _: &DocumentChanged, cx| {
                this.notify_panels(cx);
            });
        let (dock_area, dock_skin) = DockSkin::dock_area("alchitry-workspace", Some(1), window, cx);
        let center = DockLayout::v_split()
            .child(
                DockLayout::tabs()
                    .panel_view(panel_handle(editor_panel.clone()), cx)
                    .panel_view(panel_handle(summary_panel.clone()), cx),
                Some(px(480.)),
            )
            .child(
                DockLayout::tabs().panel_view(panel_handle(output_panel.clone()), cx),
                None,
            );
        let layout = DockLayout::h_split()
            .child(
                DockLayout::tabs().panel_view(panel_handle(project_panel.clone()), cx),
                Some(px(260.)),
            )
            .child(center, None);
        dock_area.update(cx, |area, cx| area.set_center(layout, window, cx));

        Self {
            dock_area,
            _dock_skin: dock_skin,
            project_panel,
            editor_panel,
            summary_panel,
            output_panel,
            shared,
            templates,
            selected_template: 0,
            selected_board: 0,
            name_input: cx.new(|cx| InputState::new(window, cx).placeholder("Project name")),
            destination_parent: None,
            show_create_project: false,
            template_error,
            _editor_subscription: editor_subscription,
            active_job: None,
        }
    }

    fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = FileDialog::new()
            .add_filter("Alchitry Project", &["alp"])
            .pick_file()
        else {
            return;
        };
        if !self.confirm_unsaved_changes("open another project", cx) {
            return;
        }
        self.open_project_path(path, window, cx);
    }

    fn open_project_path(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match ProjectSession::open(&path) {
            Ok(session) => {
                let name = session.info.name.clone();
                let file_count = session.info.files.len();
                let diagnostic_count = session.diagnostic_count;
                self.set_session(session, window, cx);
                *self.shared.status.borrow_mut() =
                    format!("Opened {name} · {file_count} files · {diagnostic_count} diagnostics");
                self.show_create_project = false;
                self.notify_panels(cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not open project: {error}");
                self.notify_panels(cx);
            }
        }
        cx.notify();
    }

    fn begin_create_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.templates.is_empty() {
            *self.shared.status.borrow_mut() = self
                .template_error
                .clone()
                .unwrap_or_else(|| "No bundled project templates are available.".to_owned());
            cx.notify();
            return;
        }
        self.selected_template = 0;
        self.selected_board = 0;
        self.destination_parent = None;
        let default_name = self.templates[0].name.clone();
        self.name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        self.show_create_project = true;
        cx.notify();
    }

    fn choose_destination(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = FileDialog::new()
            .set_title("Choose project destination")
            .pick_folder()
        {
            self.destination_parent = Some(path);
        }
        cx.notify();
    }

    fn create_selected_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirm_unsaved_changes("create a new project", cx) {
            return;
        }
        let Some(template) = self.templates.get(self.selected_template) else {
            *self.shared.status.borrow_mut() = "Select a project template.".to_owned();
            cx.notify();
            return;
        };
        let name = self.name_input.read(cx).value().to_string();
        let Some(board) = template.compatible_boards.get(self.selected_board).copied() else {
            *self.shared.status.borrow_mut() = "Select a compatible board.".to_owned();
            cx.notify();
            return;
        };
        let Some(parent) = self.destination_parent.as_ref() else {
            *self.shared.status.borrow_mut() = "Choose a destination folder first.".to_owned();
            cx.notify();
            return;
        };
        let destination = parent.join(&name);
        match ProjectSession::create(template, &name, board, destination) {
            Ok(session) => {
                let file_count = session.info.files.len();
                let diagnostic_count = session.diagnostic_count;
                self.set_session(session, window, cx);
                *self.shared.status.borrow_mut() =
                    format!("Created {name} · {file_count} files · {diagnostic_count} diagnostics");
                self.show_create_project = false;
                self.notify_panels(cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not create project: {error}");
                self.notify_panels(cx);
            }
        }
        cx.notify();
    }

    fn select_template(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.templates.is_empty() {
            return;
        }
        let count = self.templates.len() as isize;
        self.selected_template =
            (self.selected_template as isize + offset).rem_euclid(count) as usize;
        self.selected_board = 0;
        let default_name = self.templates[self.selected_template].name.clone();
        self.name_input.update(cx, |input, cx| {
            input.set_value(default_name, window, cx);
        });
        cx.notify();
    }

    fn cycle_board(&mut self, offset: isize, cx: &mut Context<Self>) {
        let Some(template) = self.templates.get(self.selected_template) else {
            return;
        };
        if template.compatible_boards.is_empty() {
            return;
        }
        let count = template.compatible_boards.len() as isize;
        self.selected_board = (self.selected_board as isize + offset).rem_euclid(count) as usize;
        cx.notify();
    }

    fn notify_panels(&self, cx: &mut Context<Self>) {
        self.project_panel.update(cx, |_, cx| cx.notify());
        self.editor_panel.update(cx, |_, cx| cx.notify());
        self.summary_panel.update(cx, |_, cx| cx.notify());
        self.output_panel.update(cx, |_, cx| cx.notify());
    }

    fn save_all(&mut self, cx: &mut Context<Self>) {
        match self.shared.documents.borrow_mut().save_all() {
            Ok(saved) => {
                *self.shared.status.borrow_mut() = if saved == 0 {
                    "All files are saved.".to_owned()
                } else {
                    format!("Saved {saved} file(s).")
                };
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
            }
        }
        self.notify_panels(cx);
        cx.notify();
    }

    fn save_project_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shared.documents.borrow().has_unsaved_changes() {
            let result = MessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Save before copying")
                .set_description("Save all open files before creating the project copy?")
                .set_buttons(MessageButtons::YesNoCancel)
                .show();
            if result != MessageDialogResult::Yes {
                return;
            }
            self.save_all(cx);
            if self.shared.documents.borrow().has_unsaved_changes() {
                return;
            }
        }
        let Some((source, name)) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| (session.info.path.clone(), session.info.name.clone()))
        else {
            *self.shared.status.borrow_mut() = "Open a project before saving a copy.".to_owned();
            cx.notify();
            return;
        };
        let Some(parent) = FileDialog::new()
            .set_title("Choose where to save the project copy")
            .pick_folder()
        else {
            return;
        };
        let destination = parent.join(format!("{name} Copy"));
        match save_project_as(&source, &destination)
            .and_then(|path| ProjectSession::open(path).map_err(std::io::Error::other))
        {
            Ok(session) => {
                let new_name = session.info.name.clone();
                self.set_session(session, window, cx);
                *self.shared.status.borrow_mut() = format!("Created independent copy: {new_name}");
                self.notify_panels(cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not save project copy: {error}");
            }
        }
        cx.notify();
    }

    fn create_new_file(&mut self, kind: NewFileKind, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirm_unsaved_changes("add a project file", cx) {
            return;
        }
        let Some((project_path, root)) = self.shared.session.borrow().as_ref().map(|session| {
            (
                session.info.path.clone(),
                session
                    .info
                    .path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_owned(),
            )
        }) else {
            *self.shared.status.borrow_mut() = "Open a project before adding files.".to_owned();
            cx.notify();
            return;
        };
        let (file_name, filter, extension) = match kind {
            NewFileKind::Lucid => ("new_module.luc", "Lucid Source", "luc"),
            NewFileKind::SystemVerilog => ("new_module.sv", "SystemVerilog Source", "sv"),
            NewFileKind::Acf => ("new_constraints.acf", "Alchitry Constraints", "acf"),
            NewFileKind::PythonTest => ("new_test.py", "Python Testbench", "py"),
        };
        let Some(path) = FileDialog::new()
            .set_title("Create project file")
            .set_directory(&root)
            .set_file_name(file_name)
            .add_filter(filter, &[extension])
            .save_file()
        else {
            return;
        };
        let module_name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(sanitize_module_name)
            .unwrap_or_else(|| "new_module".to_owned());
        let contents = match kind {
            NewFileKind::Lucid => format!("module {module_name} () {{\n}}\n"),
            NewFileKind::SystemVerilog => {
                format!("module {module_name};\nendmodule\n")
            }
            NewFileKind::Acf => "// Pin and clock constraints\n".to_owned(),
            NewFileKind::PythonTest => {
                "import cocotb\n\n\n@cocotb.test()\nasync def test_placeholder(dut):\n    assert dut is not None\n".to_owned()
            }
        };
        let relative = match path.strip_prefix(&root) {
            Ok(relative) => relative.to_owned(),
            Err(_) => {
                *self.shared.status.borrow_mut() =
                    "New files must be created inside the project directory.".to_owned();
                cx.notify();
                return;
            }
        };
        match create_project_file(&project_path, relative, kind, &contents) {
            Ok(path) => {
                *self.shared.status.borrow_mut() = format!("Created {}", path.display());
                self.refresh_project_preserving_overlays(window, cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() =
                    format!("Could not create project file: {error}");
            }
        }
        cx.notify();
    }

    fn refresh_project_preserving_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (project_path, overlays, open_paths, active_path, split) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            let overlays = self
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| document.dirty)
                .map(|document| DocumentOverlay {
                    path: document.path.clone(),
                    text: document.text.clone(),
                    role: document.role,
                })
                .collect::<Vec<_>>();
            let documents = self.shared.documents.borrow();
            let editor_panel = self.editor_panel.read(cx);
            let open_paths = editor_panel
                .open_tabs
                .iter()
                .filter_map(|id| documents.get(*id).map(|document| document.path.clone()))
                .collect::<Vec<_>>();
            let active_path = self
                .shared
                .active_file
                .borrow()
                .and_then(|id| documents.get(id).map(|document| document.path.clone()));
            (
                session.info.path.clone(),
                overlays,
                open_paths,
                active_path,
                editor_panel.split,
            )
        };
        let session = match ProjectSession::open_with_overlays(project_path, overlays) {
            Ok(session) => session,
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not refresh project: {error}");
                return;
            }
        };
        self.set_session(session, window, cx);
        if !open_paths.is_empty() {
            let ids = open_paths
                .iter()
                .filter_map(|path| {
                    self.shared
                        .documents
                        .borrow()
                        .iter()
                        .find(|document| document.path == *path)
                        .map(|document| document.id)
                })
                .collect::<Vec<_>>();
            let active = active_path.and_then(|path| {
                self.shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path == path)
                    .map(|document| document.id)
            });
            self.editor_panel.update(cx, |panel, cx| {
                panel.reset();
                for id in ids {
                    panel.open_file(id, window, cx);
                }
                if let Some(active) = active {
                    panel.open_file(active, window, cx);
                }
                if let Some(split) = split {
                    panel.split(split, window, cx);
                }
            });
        }
        self.notify_panels(cx);
    }

    fn start_build(&mut self, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() = "A job is already running.".to_owned();
            cx.notify();
            return;
        }
        if !self.confirm_save_before_job(cx) {
            return;
        }
        let Some(project) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            *self.shared.status.borrow_mut() = "Open a project before building.".to_owned();
            cx.notify();
            return;
        };
        self.launch_job(JobHandle::build(project), "Building project", cx);
    }

    fn start_simulation(&mut self, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() = "A job is already running.".to_owned();
            cx.notify();
            return;
        }
        if !self.confirm_save_before_job(cx) {
            return;
        }
        let Some(project) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            *self.shared.status.borrow_mut() = "Open a project before simulating.".to_owned();
            cx.notify();
            return;
        };
        self.launch_job(JobHandle::simulation(project), "Running simulations", cx);
    }

    fn confirm_save_before_job(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.shared.documents.borrow().has_unsaved_changes() {
            return true;
        }
        let result = MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title("Unsaved changes")
            .set_description("Save all open files before starting this job?")
            .set_buttons(MessageButtons::YesNoCancel)
            .show();
        if result != MessageDialogResult::Yes {
            return false;
        }
        self.save_all(cx);
        !self.shared.documents.borrow().has_unsaved_changes()
    }

    fn launch_job(&mut self, job: JobHandle, title: &str, cx: &mut Context<Self>) {
        *self.shared.job_output.borrow_mut() = Vec::new();
        *self.shared.status.borrow_mut() = title.to_owned();
        let id = job.control.id;
        self.active_job = Some(job.control);
        let events = job.events;
        let shell = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(event) = events.recv().await {
                let finished = matches!(
                    event,
                    JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
                );
                let _ = shell.update(cx, |shell, cx| shell.handle_job_event(id, event, cx));
                if finished {
                    break;
                }
            }
        })
        .detach();
        self.notify_panels(cx);
        cx.notify();
    }

    fn cancel_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.active_job {
            job.cancel();
            *self.shared.status.borrow_mut() = "Cancelling job…".to_owned();
            self.notify_panels(cx);
            cx.notify();
        }
    }

    fn handle_job_event(&mut self, id: u64, event: JobEvent, cx: &mut Context<Self>) {
        if !self.active_job.as_ref().is_some_and(|job| job.id == id) {
            return;
        }
        match event {
            JobEvent::Output(output) => self.append_job_output(&output),
            JobEvent::TestReport(report) => {
                self.append_job_output(&format!(
                    "{} · {} · {:?}",
                    report.file.display(),
                    report.name,
                    report.status
                ));
                if let Some(message) = report.message {
                    self.append_job_output(&message);
                }
                if let Some(traceback) = report.traceback {
                    self.append_job_output(&traceback);
                }
                self.append_job_output(&report.output);
            }
            JobEvent::Finished { message, success } => {
                *self.shared.status.borrow_mut() = message.clone();
                self.append_job_output(&message);
                if !success {
                    *self.shared.status.borrow_mut() =
                        format!("Job finished with failures: {message}");
                }
                self.active_job = None;
            }
            JobEvent::Failed(error) => {
                *self.shared.status.borrow_mut() = format!("Job failed: {error}");
                self.append_job_output(&error);
                self.active_job = None;
            }
            JobEvent::Cancelled => {
                *self.shared.status.borrow_mut() = "Job cancelled.".to_owned();
                self.append_job_output("Job cancelled.");
                self.active_job = None;
            }
        }
        self.notify_panels(cx);
        cx.notify();
    }

    fn append_job_output(&mut self, output: &str) {
        let mut lines = self.shared.job_output.borrow_mut();
        lines.extend(output.lines().map(str::to_owned));
        if lines.len() > 2_000 {
            let excess = lines.len() - 2_000;
            lines.drain(0..excess);
        }
    }

    fn split_editor(
        &mut self,
        orientation: SplitOrientation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor_panel.update(cx, |panel, cx| {
            panel.split(orientation, window, cx);
        });
        cx.notify();
    }

    fn close_editor_split(&mut self, cx: &mut Context<Self>) {
        self.editor_panel
            .update(cx, |panel, cx| panel.close_split(cx));
        cx.notify();
    }

    fn confirm_unsaved_changes(&mut self, operation: &str, cx: &mut Context<Self>) -> bool {
        if !self.shared.documents.borrow().has_unsaved_changes() {
            return true;
        }
        let result = MessageDialog::new()
            .set_level(MessageLevel::Warning)
            .set_title("Unsaved changes")
            .set_description(format!("Save your changes before you {operation}?"))
            .set_buttons(MessageButtons::YesNoCancel)
            .show();
        match result {
            MessageDialogResult::Yes => {
                self.save_all(cx);
                !self.shared.documents.borrow().has_unsaved_changes()
            }
            MessageDialogResult::No => true,
            _ => false,
        }
    }

    fn set_session(
        &mut self,
        mut session: ProjectSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let documents = std::mem::take(&mut session.documents);
        let active_file = session.info.files.first().map(|file| file.id);
        let generation = session.analysis.generation();
        let analysis_events = session.analysis.take_events();
        *self.shared.documents.borrow_mut() = documents;
        *self.shared.active_file.borrow_mut() = active_file;
        self.shared.generation.set(generation);
        *self.shared.session.borrow_mut() = Some(session);
        self.editor_panel.update(cx, |panel, cx| {
            panel.reset();
            if let Some(file) = active_file {
                panel.open_file(file, window, cx);
            } else {
                cx.notify();
            }
        });
        if let Some(events) = analysis_events {
            let shell = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                while let Ok(event) = events.recv().await {
                    let _ = shell.update(cx, |shell, cx| shell.handle_analysis_event(event, cx));
                }
            })
            .detach();
        }
    }

    fn handle_analysis_event(
        &mut self,
        event: crate::analysis::AnalysisEvent,
        cx: &mut Context<Self>,
    ) {
        if self.shared.generation.get() != event.generation {
            return;
        }
        let diagnostic_count = event.diagnostics.len();
        let accepted = {
            let mut session = self.shared.session.borrow_mut();
            let Some(session) = session.as_mut() else {
                return;
            };
            if session.analysis.current_sequence() != event.sequence {
                return;
            }
            session.diagnostic_count = diagnostic_count;
            true
        };
        if !accepted {
            return;
        }
        *self.shared.status.borrow_mut() = if let Some(error) = event.error {
            format!("Analysis failed: {error}")
        } else {
            format!("Analysis complete · {diagnostic_count} diagnostics")
        };
        self.notify_panels(cx);
        cx.notify();
    }

    fn render_create_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let template = self.templates.get(self.selected_template);
        let template_name = template
            .map(|template| template.name.clone())
            .unwrap_or_default();
        let template_description = template
            .map(|template| template.description.clone())
            .unwrap_or_default();
        let board = template
            .and_then(|template| template.compatible_boards.get(self.selected_board))
            .map(|board| board.name().to_owned())
            .unwrap_or_else(|| "No compatible boards".to_owned());
        let destination = self
            .destination_parent
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Choose a destination folder".to_owned());

        div()
            .flex()
            .flex_col()
            .gap_4()
            .p_8()
            .max_w(px(720.))
            .child(div().text_xl().font_semibold().child("Create a project"))
            .child(div().text_sm().child("Template"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("previous-template")
                            .outline()
                            .label("‹")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_template(-1, window, cx)
                            })),
                    )
                    .child(div().flex_1().child(template_name))
                    .child(Button::new("next-template").outline().label("›").on_click(
                        cx.listener(|this, _, window, cx| this.select_template(1, window, cx)),
                    )),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(rgb(0x9ca3af))
                    .child(template_description),
            )
            .child(div().text_sm().child("Project name"))
            .child(Input::new(&self.name_input))
            .child(div().text_sm().child("Compatible board"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("previous-board")
                            .outline()
                            .label("‹")
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_board(-1, cx))),
                    )
                    .child(div().flex_1().child(board))
                    .child(
                        Button::new("next-board")
                            .outline()
                            .label("›")
                            .on_click(cx.listener(|this, _, _, cx| this.cycle_board(1, cx))),
                    ),
            )
            .child(div().text_sm().child("Destination"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("choose-destination")
                            .outline()
                            .label("Choose folder…")
                            .on_click(cx.listener(|this, _, _, cx| this.choose_destination(cx))),
                    )
                    .child(div().flex_1().text_sm().child(destination)),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        Button::new("create-project")
                            .primary()
                            .label("Create")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_selected_project(window, cx)
                            })),
                    )
                    .child(
                        Button::new("cancel-create")
                            .outline()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_create_project = false;
                                cx.notify();
                            })),
                    ),
            )
    }
}

impl Render for WorkspaceShell {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(WORKSPACE_CONTEXT)
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(0x1e1e1e))
            .text_color(rgb(0xd4d4d4))
            .on_action(cx.listener(Self::on_open_project))
            .on_action(cx.listener(Self::on_new_project))
            .on_action(cx.listener(Self::on_save_files))
            .on_action(cx.listener(Self::on_save_project_copy))
            .on_action(cx.listener(Self::on_new_lucid_file))
            .on_action(cx.listener(Self::on_new_system_verilog_file))
            .on_action(cx.listener(Self::on_new_acf_file))
            .on_action(cx.listener(Self::on_new_python_testbench))
            .on_action(cx.listener(Self::on_build_project))
            .on_action(cx.listener(Self::on_run_simulation))
            .on_action(cx.listener(Self::on_cancel_job))
            .child(
                TitleBar::new()
                    .on_close_window(cx.listener(|this, _, window, cx| {
                        if this.confirm_unsaved_changes("close the window", cx) {
                            window.remove_window();
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_1()
                            .child(
                                Button::new("application-menu")
                                    .ghost()
                                    .small()
                                    .label("☰")
                                    .dropdown_menu(|menu, _, _| {
                                        menu.menu("New Project", Box::new(NewProject))
                                            .menu("Open Project", Box::new(OpenProject))
                                            .menu("Save Files", Box::new(SaveFiles))
                                            .menu("Save Project As", Box::new(SaveProjectCopy))
                                            .separator()
                                            .menu("New Lucid File", Box::new(NewLucidFile))
                                            .menu("New SystemVerilog File", Box::new(NewSystemVerilogFile))
                                            .menu("New ACF File", Box::new(NewAcfFile))
                                            .menu("New Python Testbench", Box::new(NewPythonTestbench))
                                    }),
                            )
                    .child(div().text_sm().font_semibold().child("Alchitry Labs"))
                    .child(div().flex_1())
                    .child(
                        Button::new("save-files")
                            .ghost()
                            .small()
                            .label("Save")
                            .on_click(cx.listener(|this, _, _, cx| this.save_all(cx))),
                    )
                    .child(
                        Button::new("build-project")
                            .ghost()
                            .small()
                            .label("Build")
                            .on_click(cx.listener(|this, _, _, cx| this.start_build(cx))),
                    )
                    .child(
                        Button::new("run-simulation")
                            .ghost()
                            .small()
                            .label("Run")
                            .on_click(cx.listener(|this, _, _, cx| this.start_simulation(cx))),
                    )
                    .child(
                        Button::new("cancel-job")
                            .ghost()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_job(cx))),
                    )
                    .child(
                        Button::new("split-horizontal")
                            .ghost()
                            .small()
                            .label("Split ↔")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.split_editor(SplitOrientation::Horizontal, window, cx)
                            })),
                    )
                    .child(
                        Button::new("split-vertical")
                            .ghost()
                            .small()
                            .label("Split ↕")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.split_editor(SplitOrientation::Vertical, window, cx)
                            })),
                    )
                    .child(
                        Button::new("close-split")
                            .ghost()
                            .small()
                            .label("× Split")
                            .on_click(cx.listener(|this, _, _, cx| this.close_editor_split(cx))),
                    )
                    .child(
                        Button::new("open-project")
                            .ghost()
                            .small()
                            .label("Open")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_project(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("new-project")
                            .ghost()
                            .small()
                            .label("New")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin_create_project(window, cx)
                            })),
                    ),
            )
            .child(if self.show_create_project {
                self.render_create_form(cx).into_any_element()
            } else {
                self.dock_area.clone().into_any_element()
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(26.))
                    .px_3()
                    .bg(rgb(0x007acc))
                    .text_xs()
                    .child(self.shared.status.borrow().clone()),
            )
    }
}

impl WorkspaceShell {
    fn on_open_project(&mut self, _: &OpenProject, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project(window, cx);
    }

    fn on_new_project(&mut self, _: &NewProject, window: &mut Window, cx: &mut Context<Self>) {
        self.begin_create_project(window, cx);
    }

    fn on_save_files(&mut self, _: &SaveFiles, _: &mut Window, cx: &mut Context<Self>) {
        self.save_all(cx);
    }

    fn on_save_project_copy(
        &mut self,
        _: &SaveProjectCopy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.save_project_copy(window, cx);
    }

    fn on_new_lucid_file(&mut self, _: &NewLucidFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Lucid, window, cx);
    }

    fn on_new_system_verilog_file(
        &mut self,
        _: &NewSystemVerilogFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::SystemVerilog, window, cx);
    }

    fn on_new_acf_file(&mut self, _: &NewAcfFile, window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_file(NewFileKind::Acf, window, cx);
    }

    fn on_new_python_testbench(
        &mut self,
        _: &NewPythonTestbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_new_file(NewFileKind::PythonTest, window, cx);
    }

    fn on_build_project(&mut self, _: &BuildProject, _: &mut Window, cx: &mut Context<Self>) {
        self.start_build(cx);
    }

    fn on_run_simulation(&mut self, _: &RunSimulation, _: &mut Window, cx: &mut Context<Self>) {
        self.start_simulation(cx);
    }

    fn on_cancel_job(&mut self, _: &CancelJob, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_job(cx);
    }
}

struct ProjectPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    editor_panel: Entity<EditorPanel>,
}

impl EventEmitter<PanelEvent> for ProjectPanel {}

impl Focusable for ProjectPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectPanel"
    }
}

impl Panel for ProjectPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project"
    }
}

impl Render for ProjectPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.shared.session.borrow();
        let mut content = div().flex().flex_col().gap_1().p_3().text_sm();
        if let Some(session) = session.as_ref() {
            content = content.child(div().font_semibold().child(session.info.name.clone()));
            for group in session.file_groups() {
                content = content.child(
                    div()
                        .mt_3()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0x9ca3af))
                        .child(group.name),
                );
                for file in group.files {
                    let is_dirty = self
                        .shared
                        .documents
                        .borrow()
                        .get(file.id)
                        .is_some_and(|document| document.dirty);
                    let label = if is_dirty {
                        format!("{} *", file.label)
                    } else {
                        file.label
                    };
                    let id = file.id;
                    content = content.child(
                        Button::new(format!("project-file-{}", id.0))
                            .ghost()
                            .label(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                *this.shared.active_file.borrow_mut() = Some(id);
                                this.editor_panel.update(cx, |panel, cx| {
                                    panel.open_file(id, window, cx);
                                });
                            })),
                    );
                }
            }
            if !session.info.ip_cores.is_empty() {
                content = content.child(
                    div()
                        .mt_3()
                        .text_xs()
                        .font_semibold()
                        .text_color(rgb(0x9ca3af))
                        .child("IP Cores"),
                );
                for core in &session.info.ip_cores {
                    content = content.child(div().pl_3().child(core.name.clone()));
                }
            }
        } else {
            content = content.child(
                div()
                    .text_color(rgb(0x9ca3af))
                    .child("Open or create a project"),
            );
        }
        content
    }
}

struct EditorPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    editors: HashMap<FileId, Vec<Entity<EditorState>>>,
    subscriptions: HashMap<FileId, Vec<Subscription>>,
    open_tabs: Vec<FileId>,
    split: Option<SplitOrientation>,
}

impl EventEmitter<PanelEvent> for EditorPanel {}
impl EventEmitter<DocumentChanged> for EditorPanel {}

#[derive(Clone, Debug)]
struct DocumentChanged;

impl Focusable for EditorPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for EditorPanel {
    fn panel_name(&self) -> &'static str {
        "EditorPanel"
    }
}

impl Panel for EditorPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.shared
            .active_file
            .borrow()
            .and_then(|id| {
                self.shared.documents.borrow().get(id).map(|document| {
                    format!(
                        "{}{}",
                        document
                            .path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy(),
                        if document.dirty { " *" } else { "" }
                    )
                })
            })
            .unwrap_or_else(|| "Editor".to_owned())
    }
}

impl EditorPanel {
    fn reset(&mut self) {
        self.subscriptions.clear();
        self.editors.clear();
        self.open_tabs.clear();
        self.split = None;
    }

    fn open_file(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        *self.shared.active_file.borrow_mut() = Some(file);
        if !self.open_tabs.contains(&file) {
            self.open_tabs.push(file);
        }
        let Some(document) = self.shared.documents.borrow().get(file).cloned() else {
            cx.notify();
            return;
        };
        let wanted = if self.split.is_some() { 2 } else { 1 };
        while self.editors.get(&file).map_or(0, Vec::len) < wanted {
            let language = editor_language(document.language);
            let editor = cx.new(|cx| {
                EditorState::new(window, cx)
                    .language(language)
                    .line_number(true)
                    .folding(true)
                    .tab_size(TabSize {
                        tab_size: 4,
                        hard_tabs: false,
                    })
                    .default_value(document.text.clone())
            });
            let provider = Rc::new(WorkspaceLanguageProvider::new(self.shared.clone(), file));
            let shared = self.shared.clone();
            let editor_panel = cx.entity().downgrade();
            let show_document = show_document_handler(shared, editor_panel);
            editor.update(cx, |state, cx| {
                state.set_highlighter_factory(highlighter_factory(), cx);
                state.set_highlighter(language, cx);
                state.lsp_mut().completion_provider = Some(provider.clone());
                state.lsp_mut().hover_provider = Some(provider.clone());
                state.lsp_mut().definition_provider = Some(provider);
                state.lsp_mut().show_document = Some(show_document);
            });
            let subscription = cx.subscribe(&editor, move |this, state, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.update_document(file, state.read(cx).value().to_string(), cx);
                }
            });
            self.editors.entry(file).or_default().push(editor);
            self.subscriptions
                .entry(file)
                .or_default()
                .push(subscription);
        }
        cx.notify();
    }

    fn split(
        &mut self,
        orientation: SplitOrientation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = *self.shared.active_file.borrow() else {
            return;
        };
        self.split = Some(orientation);
        self.open_file(file, window, cx);
    }

    fn close_split(&mut self, cx: &mut Context<Self>) {
        self.split = None;
        for editors in self.editors.values_mut() {
            editors.truncate(1);
        }
        for subscriptions in self.subscriptions.values_mut() {
            subscriptions.truncate(1);
        }
        cx.notify();
    }

    fn close_tab(&mut self, file: FileId, cx: &mut Context<Self>) {
        self.open_tabs.retain(|candidate| *candidate != file);
        self.editors.remove(&file);
        self.subscriptions.remove(&file);
        if *self.shared.active_file.borrow() == Some(file) {
            *self.shared.active_file.borrow_mut() = self.open_tabs.last().copied();
        }
        cx.notify();
    }

    fn update_document(&mut self, file: FileId, text: String, cx: &mut Context<Self>) {
        if !self
            .shared
            .documents
            .borrow_mut()
            .update_text(file, text.clone())
        {
            return;
        }
        let Some(document) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if let Some(session) = self.shared.session.borrow().as_ref() {
            match session.analysis.update_document(
                document.id,
                document.path.clone(),
                text,
                document.role,
                document.revision,
            ) {
                Ok(_) => {
                    *self.shared.status.borrow_mut() = format!(
                        "Analyzing {} · revision {}",
                        document.path.display(),
                        document.revision
                    );
                }
                Err(error) => {
                    *self.shared.status.borrow_mut() = format!("Analysis update failed: {error}");
                }
            }
        }
        cx.emit(DocumentChanged);
        cx.notify();
    }
}

impl Render for EditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(file) = *self.shared.active_file.borrow() else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Open or create a project, then select a source file.");
        };
        self.synchronize_views(window, cx);
        let Some(editors) = self.editors.get(&file) else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Select a project file to open it.");
        };
        let read_only = self
            .shared
            .documents
            .borrow()
            .get(file)
            .is_some_and(|document| document.read_only);
        let mut tabs = div()
            .flex()
            .flex_row()
            .items_center()
            .h(px(34.))
            .bg(rgb(0x252526));
        for tab in self.open_tabs.clone() {
            let Some(document) = self.shared.documents.borrow().get(tab).cloned() else {
                continue;
            };
            let label = format!(
                "{}{}",
                document
                    .path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                if document.dirty { " *" } else { "" }
            );
            tabs = tabs.child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        Button::new(format!("editor-tab-{}", tab.0))
                            .ghost()
                            .label(label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                *this.shared.active_file.borrow_mut() = Some(tab);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(format!("close-editor-tab-{}", tab.0))
                            .ghost()
                            .label("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_tab(tab, cx);
                            })),
                    ),
            );
        }
        let mut editor_content = div()
            .flex()
            .size_full()
            .font_family("JetBrains Mono")
            .text_size(px(13.));
        match (self.split, editors.as_slice()) {
            (Some(SplitOrientation::Horizontal), [first, second, ..]) => {
                editor_content = editor_content
                    .flex_row()
                    .child(Editor::new(first).size_full().readonly(read_only))
                    .child(Editor::new(second).size_full().readonly(read_only));
            }
            (Some(SplitOrientation::Vertical), [first, second, ..]) => {
                editor_content = editor_content
                    .flex_col()
                    .child(Editor::new(first).size_full().readonly(read_only))
                    .child(Editor::new(second).size_full().readonly(read_only));
            }
            (_, [editor, ..]) => {
                editor_content =
                    editor_content.child(Editor::new(editor).size_full().readonly(read_only));
            }
            _ => {}
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(tabs)
            .child(editor_content)
    }
}

impl EditorPanel {
    fn synchronize_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let documents = self
            .shared
            .documents
            .borrow()
            .iter()
            .cloned()
            .collect::<Vec<_>>();
        for document in documents {
            let Some(editors) = self.editors.get(&document.id) else {
                continue;
            };
            for editor in editors {
                let current = editor.read(cx).value().to_string();
                if current == document.text {
                    continue;
                }
                let Some((range, replacement)) = minimal_text_edit(&current, &document.text) else {
                    continue;
                };
                editor.update(cx, |state, cx| {
                    state.replace_text_in_range(Some(range), &replacement, window, cx);
                });
            }
        }
    }
}

fn minimal_text_edit(current: &str, updated: &str) -> Option<(std::ops::Range<usize>, String)> {
    if current == updated {
        return None;
    }
    let mut prefix = current
        .bytes()
        .zip(updated.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while prefix > 0 && (!current.is_char_boundary(prefix) || !updated.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut current_end = current.len();
    let mut updated_end = updated.len();
    while current_end > prefix && updated_end > prefix {
        let Some((current_start, current_char)) = current[..current_end].char_indices().next_back()
        else {
            break;
        };
        let Some((updated_start, updated_char)) = updated[..updated_end].char_indices().next_back()
        else {
            break;
        };
        if current_char != updated_char {
            break;
        }
        current_end = current_start;
        updated_end = updated_start;
    }
    Some((prefix..current_end, updated[prefix..updated_end].to_owned()))
}

fn editor_language(language: Language) -> &'static str {
    match language {
        Language::Lucid => "lucid",
        Language::SystemVerilog | Language::SystemVerilogHeader => "verilog",
        Language::Python => "python",
        Language::Acf => "acf",
        Language::NativeConstraint(_) => "text",
        Language::Alp => "json",
    }
}

fn sanitize_module_name(value: &str) -> String {
    let mut name = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.is_empty()
        || name
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_digit())
    {
        name.insert(0, '_');
    }
    name
}

struct ProjectSummaryPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
}

impl EventEmitter<PanelEvent> for ProjectSummaryPanel {}

impl Focusable for ProjectSummaryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectSummaryPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectSummaryPanel"
    }
}

impl Panel for ProjectSummaryPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project Summary"
    }
}

impl Render for ProjectSummaryPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Open or create a project to see its summary.");
        };
        let board = session
            .info
            .board
            .map(|board| board.name())
            .unwrap_or("Unknown");
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child(session.info.name.clone()),
            )
            .child(format!("Board: {board}"))
            .child(format!(
                "Top module: {}",
                session.info.top.as_deref().unwrap_or("Not selected")
            ))
            .child(format!("{} project files", session.info.files.len()))
            .child(format!("{} live diagnostics", session.diagnostic_count))
    }
}

struct OutputPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
}

impl EventEmitter<PanelEvent> for OutputPanel {}

impl Focusable for OutputPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for OutputPanel {
    fn panel_name(&self) -> &'static str {
        "OutputPanel"
    }
}

impl Panel for OutputPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Output"
    }
}

impl Render for OutputPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mut content = div()
            .flex()
            .flex_col()
            .gap_1()
            .size_full()
            .p_3()
            .text_sm()
            .child(self.shared.status.borrow().clone());
        if let Some(session) = self.shared.session.borrow().as_ref() {
            for diagnostic in session.analysis.diagnostics() {
                content = content.child(
                    div()
                        .text_color(match diagnostic.severity {
                            alchitry_diagnostics::Severity::Error => rgb(0xf48771),
                            alchitry_diagnostics::Severity::Warning => rgb(0xcca700),
                            alchitry_diagnostics::Severity::Info => rgb(0x75beff),
                        })
                        .child(format!(
                            "{}: {}",
                            diagnostic.severity.as_str(),
                            diagnostic.message
                        )),
                );
            }
        }
        for line in self.shared.job_output.borrow().iter() {
            content = content.child(div().child(line.clone()));
        }
        content
    }
}

fn main() {
    application().with_assets(assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        let open_shortcut = if cx.platform_info().is_mac() {
            KeyBinding::new("cmd-o", OpenProject, Some(WORKSPACE_CONTEXT))
        } else {
            KeyBinding::new("ctrl-o", OpenProject, Some(WORKSPACE_CONTEXT))
        };
        let new_shortcut = if cx.platform_info().is_mac() {
            KeyBinding::new("cmd-shift-n", NewProject, Some(WORKSPACE_CONTEXT))
        } else {
            KeyBinding::new("ctrl-shift-n", NewProject, Some(WORKSPACE_CONTEXT))
        };
        let save_shortcut = if cx.platform_info().is_mac() {
            KeyBinding::new("cmd-s", SaveFiles, Some(WORKSPACE_CONTEXT))
        } else {
            KeyBinding::new("ctrl-s", SaveFiles, Some(WORKSPACE_CONTEXT))
        };
        let save_copy_shortcut = if cx.platform_info().is_mac() {
            KeyBinding::new("cmd-shift-s", SaveProjectCopy, Some(WORKSPACE_CONTEXT))
        } else {
            KeyBinding::new("ctrl-shift-s", SaveProjectCopy, Some(WORKSPACE_CONTEXT))
        };
        cx.bind_keys([
            open_shortcut,
            new_shortcut,
            save_shortcut,
            save_copy_shortcut,
        ]);
        cx.set_menus(vec![Menu::new("File").items([
            MenuItem::action("Open Project…", OpenProject),
            MenuItem::action("New Project…", NewProject),
            MenuItem::action("Save", SaveFiles),
            MenuItem::action("Save Project Copy…", SaveProjectCopy),
            MenuItem::action("New Lucid File…", NewLucidFile),
            MenuItem::action("New SystemVerilog File…", NewSystemVerilogFile),
            MenuItem::action("New ACF Constraint…", NewAcfFile),
            MenuItem::action("New Python Testbench…", NewPythonTestbench),
            MenuItem::action("Build Project", BuildProject),
            MenuItem::action("Run Simulation", RunSimulation),
            MenuItem::action("Cancel Job", CancelJob),
        ])]);
        open_window(TitleBar::window_options(), cx, |window, cx| {
            let shell = cx.new(|cx| WorkspaceShell::new(window, cx));
            let weak_shell = shell.downgrade();
            window.on_window_should_close(cx, move |_, cx| {
                weak_shell
                    .update(cx, |shell, cx| {
                        shell.confirm_unsaved_changes("close the window", cx)
                    })
                    .unwrap_or(true)
            });
            shell
        })
        .detach_and_log_err(cx);
    });
}

#[cfg(test)]
mod tests {
    use super::{minimal_text_edit, sanitize_module_name};

    #[test]
    fn minimal_editor_sync_edits_preserve_unicode_boundaries() {
        let current = "before 😀 after";
        let updated = "before 🚀 after";
        let (range, replacement) = minimal_text_edit(current, updated).unwrap();
        assert!(current.is_char_boundary(range.start));
        assert!(current.is_char_boundary(range.end));
        assert_eq!(
            format!(
                "{}{}{}",
                &current[..range.start],
                replacement,
                &current[range.end..]
            ),
            updated
        );

        let (range, replacement) = minimal_text_edit("same", "same text").unwrap();
        assert_eq!(range, 4..4);
        assert_eq!(replacement, " text");
    }

    #[test]
    fn new_hdl_module_names_are_valid_identifiers() {
        assert_eq!(sanitize_module_name("my counter.v1"), "my_counter_v1");
        assert_eq!(sanitize_module_name("123-counter"), "_123_counter");
    }
}
