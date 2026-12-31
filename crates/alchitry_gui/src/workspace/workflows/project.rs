use std::path::{Path, PathBuf};

use crate::{
    services::document::{DocumentModel, ExternalFileState},
    services::project::{DocumentOverlay, ProjectSession},
    ui::{AlchitryDialogOptions, ConfirmationPrompt},
};
use alchitry_boards::{Board, FpgaFamily};
use alchitry_diagnostics::FileId;
use alchitry_library::Template;
use alchitry_project::{
    CORES_DIR, FileRole, ImportConflictPolicy, ImportFileCategory, ImportFileOptions,
    ImportPlanEntry, ImportedFileDisposition, Language, ModuleDeclaration, NewFileKind,
    add_project_components, copy_component_to_project, create_project_file, delete_project_file,
    import_project_files, module_declarations, plan_project_file_imports,
    python_testbench_template, rename_project_file, save_project_as,
    system_verilog_testbench_template,
};
use gpui_kit::{Context, Focusable as _, Size, Window, px};
use rfd::AsyncFileDialog;

use crate::windows::{
    new_file::{NewFileDialog, NewFileDialogDefaults},
    new_project::NewProjectDialog,
};

use crate::workspace::{SharedWorkspace, WorkspaceShell};

impl WorkspaceShell {
    pub(crate) fn open_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        let initial_dir = self.open_project_dialog_directory();
        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new().add_filter("Alchitry Project", &["alp"]);
            if let Some(dir) = initial_dir {
                dialog = dialog.set_directory(dir);
            }
            let path = dialog
                .pick_file()
                .await
                .map(|file| file.path().to_path_buf());
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let Some(path) = path else {
                    return;
                };
                shell.with_close_changes_resolved(
                    "open another project".to_owned(),
                    window,
                    cx,
                    move |shell, window, cx| shell.open_project_path(path, window, cx),
                );
            });
        })
        .detach();
    }

    fn open_project_dialog_directory(&self) -> Option<PathBuf> {
        let current_project = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone());
        let workspace = self.settings_store.default_workspace();
        open_project_initial_directory(current_project.as_deref(), &workspace)
    }

    pub(crate) fn open_recent_project(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !path.is_file() {
            *self.shared.status.borrow_mut() =
                format!("Project file not found at `{}`.", path.display());
            self.notify_panels(cx);
            cx.notify();
            return;
        }
        self.with_unsaved_confirmation(
            "open another project".to_owned(),
            true,
            window,
            cx,
            move |shell, window, cx| {
                shell.open_project_path_with_source(path, "recent", window, cx);
            },
        );
    }

    pub(crate) fn remove_recent_project(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.settings_store.remove_recent_project(path);
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn clear_recent_projects(&mut self, cx: &mut Context<Self>) {
        self.settings_store.clear_recent_projects();
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn open_top_module(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let top_file = self.shared.session.borrow().as_ref().and_then(|session| {
            session
                .info
                .top_file
                .or_else(|| session.info.files.first().map(|file| file.id))
        });
        if let Some(file) = top_file {
            self.open_file(file, window, cx);
        }
    }

    pub(crate) fn open_project_path(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_project_path_with_source(path, "open", window, cx);
    }

    pub(crate) fn open_project_path_with_source(
        &mut self,
        path: PathBuf,
        source: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let library = self.settings_store.settings().component_library();
        #[cfg(test)]
        {
            match ProjectSession::open_with_library(&path, &library) {
                Ok(session) => {
                    self.finish_open_project_session(session, None, source, window, cx);
                }
                Err(error) => {
                    self.handle_open_project_error(&path, error, cx);
                }
            }
            cx.notify();
        }
        #[cfg(not(test))]
        {
            self.project_open_id = self.project_open_id.wrapping_add(1);
            let open_id = self.project_open_id;
            let label = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::to_owned)
                .unwrap_or_else(|| path.display().to_string());
            *self.shared.status.borrow_mut() = format!("Opening {label}…");
            cx.notify();

            let load_path = path.clone();
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let session =
                            ProjectSession::open_with_library_deferred(&load_path, &library)?;
                        let last_build = session.info.board.and_then(|board| {
                            let project_directory =
                                session.info.path.parent().unwrap_or_else(|| Path::new("."));
                            let build_directory = project_directory.join("build");
                            build_directory.is_dir().then(|| {
                                let has_sv = session.info.files.iter().any(|file| {
                                    file.language == alchitry_project::Language::SystemVerilog
                                });
                                let live_name_map = alchitry_build::build_name_map_needs_refresh(
                                    &build_directory,
                                    has_sv,
                                )
                                .then(|| session.analysis.pending_name_map())
                                .flatten();
                                let reports = alchitry_build::read_build_reports_with_live_name_map(
                                    &build_directory,
                                    board,
                                    None,
                                    live_name_map.as_ref(),
                                );
                                crate::workspace::BuildState::Previous {
                                    timing: reports.timing,
                                    utilization: reports.utilization,
                                }
                            })
                        });
                        Ok::<_, String>((session, last_build))
                    })
                    .await;
                let _ = this.update_in(cx, |shell, window, cx| {
                    if shell.project_open_id != open_id {
                        return;
                    }
                    match result {
                        Ok((session, last_build)) => {
                            shell.finish_open_project_session(
                                session,
                                Some(last_build),
                                source,
                                window,
                                cx,
                            );
                        }
                        Err(error) => {
                            shell.handle_open_project_error(&path, error, cx);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn finish_open_project_session(
        &mut self,
        session: ProjectSession,
        preloaded_build: Option<Option<crate::workspace::BuildState>>,
        source: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = session.info.name.clone();
        let board_name = session.info.board.map_or("Unknown", Board::name);
        let file_count = session.info.files.len();
        let diagnostic_count = session.diagnostic_count;
        let diagnostics_pending = session.diagnostics_pending;
        self.set_session_with_preloaded_build(session, true, preloaded_build, window, cx);
        alchitry_analytics::track_event(
            "project_opened",
            alchitry_analytics::Props::new()
                .with("board", board_name)
                .with("source", source),
        );
        alchitry_analytics::add_breadcrumb(
            "project",
            format!("Opened project ({board_name}, source={source})"),
        );
        *self.shared.status.borrow_mut() = if diagnostics_pending {
            format!("Opened {name} · {file_count} files · Analyzing…")
        } else {
            format!("Opened {name} · {file_count} files · {diagnostic_count} diagnostics")
        };
        self.notify_panels(cx);
    }

    fn handle_open_project_error(&mut self, path: &Path, error: String, cx: &mut Context<Self>) {
        if self
            .settings_store
            .settings()
            .last_project
            .as_ref()
            .is_some_and(|saved| saved == path)
        {
            self.settings_store.set_last_project(None);
        }
        *self.shared.status.borrow_mut() = format!("Could not open project: {error}");
        self.notify_panels(cx);
    }

    pub(crate) fn begin_create_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.templates.is_empty() {
            *self.shared.status.borrow_mut() = self
                .template_error
                .clone()
                .unwrap_or_else(|| "No bundled project templates are available.".to_owned());
            cx.notify();
            return;
        }
        let templates = self.templates.clone();
        let workspace = self.settings_store.default_workspace();
        let git_available = self.resolve_git_binary().is_some();
        let dialog_shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new("New Project").min_size(Size {
                width: px(500.),
                height: px(400.),
            }),
            window,
            cx,
            move |window, cx| {
                NewProjectDialog::new(
                    dialog_shell,
                    main_window,
                    templates,
                    workspace,
                    git_available,
                    window,
                    cx,
                )
            },
        );
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn create_project_from_template(
        &mut self,
        template: Template,
        name: String,
        board: Board,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.create_project_from_template_with_git(template, name, board, parent, false, window, cx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_project_from_template_with_git(
        &mut self,
        template: Template,
        name: String,
        board: Board,
        parent: PathBuf,
        create_git_repo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let destination = parent.join(&name);
        if self.shared.session.borrow().is_some() {
            self.prepare_close_documents(window, cx);
            if self.has_unresolved_close_documents(cx) {
                self.with_close_changes_resolved(
                    "create a new project".to_owned(),
                    window,
                    cx,
                    move |shell, window, cx| {
                        if let Err(error) = shell.create_project_from_template_now(
                            template,
                            name,
                            board,
                            destination,
                            create_git_repo,
                            window,
                            cx,
                        ) {
                            *shell.shared.status.borrow_mut() = error;
                            cx.notify();
                        }
                    },
                );
                return Ok(());
            }
        }
        self.create_project_from_template_now(
            template,
            name,
            board,
            destination,
            create_git_repo,
            window,
            cx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_project_from_template_now(
        &mut self,
        template: Template,
        name: String,
        board: Board,
        destination: PathBuf,
        create_git_repo: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let workspace = destination
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        let library = self.settings_store.settings().component_library();
        let session = ProjectSession::create_with_library(
            &template,
            &name,
            board,
            destination.clone(),
            &library,
        )
        .map_err(|error| format!("Could not create project: {error}"))?;
        let git_init_warning = if create_git_repo {
            match self.resolve_git_binary() {
                Some(binary) => crate::services::git::init_repo_with_initial_commit(
                    &destination,
                    "Project created",
                    &binary,
                )
                .err(),
                None => Some("Git is not installed.".to_owned()),
            }
        } else {
            None
        };
        let project_path = session.info.path.clone();
        let file_count = session.info.files.len();
        let diagnostic_count = session.diagnostic_count;
        self.set_session(session, window, cx);
        self.settings_store.set_workspace(workspace);
        alchitry_analytics::track_event(
            "project_created",
            alchitry_analytics::Props::new()
                .with("board", board.name())
                .with("template", template.name.clone()),
        );
        alchitry_analytics::add_breadcrumb(
            "project",
            format!("Created project ({}, {})", board.name(), template.name),
        );
        let cores_dir = project_path
            .parent()
            .map(|parent| parent.join(CORES_DIR))
            .unwrap_or_else(|| PathBuf::from(CORES_DIR));
        let needs_initial_ip = board.family() == FpgaFamily::Artix7
            && (template.requires_mig || cores_dir.join("initial.tcl").is_file());
        if needs_initial_ip && self.active_job.is_none() {
            let config = self.settings_store.settings().to_build_config();
            self.refresh_project_after_job = true;
            self.focus_output_panel(window, cx);
            self.launch_job(
                crate::services::jobs::JobHandle::initialize_template_ip_cores(
                    project_path,
                    board,
                    cores_dir,
                    template.requires_mig,
                    config.vivado_path,
                ),
                "Generating template IP cores",
                window,
                cx,
            );
        } else if let Some(warning) = git_init_warning {
            *self.shared.status.borrow_mut() =
                format!("Created {name} · Git init failed: {warning}");
        } else {
            *self.shared.status.borrow_mut() =
                format!("Created {name} · {file_count} files · {diagnostic_count} diagnostics");
        }
        self.notify_panels(cx);
        cx.notify();
        Ok(())
    }

    pub(in crate::workspace) fn save_project_copy(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_unsaved_confirmation(
            "save a project copy".to_owned(),
            false,
            window,
            cx,
            |shell, window, cx| shell.choose_copy_destination(window, cx),
        );
    }

    fn choose_copy_destination(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let parent = AsyncFileDialog::new()
                .set_title("Choose where to save the project copy")
                .pick_folder()
                .await
                .map(|folder| folder.path().to_path_buf());
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let Some(parent) = parent else {
                    return;
                };
                shell.create_project_copy(source, name, parent, window, cx);
            });
        })
        .detach();
    }

    fn create_project_copy(
        &mut self,
        source: PathBuf,
        name: String,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let destination = parent.join(format!("{name} Copy"));
        let library = self.settings_store.settings().component_library();
        match save_project_as(&source, &destination).and_then(|path| {
            ProjectSession::open_with_library(path, &library).map_err(std::io::Error::other)
        }) {
            Ok(session) => {
                let new_name = session.info.name.clone();
                let board_name = session.info.board.map_or("Unknown", Board::name);
                self.set_session(session, window, cx);
                alchitry_analytics::track_event(
                    "project_copied",
                    alchitry_analytics::Props::new().with("board", board_name),
                );
                *self.shared.status.borrow_mut() = format!("Created independent copy: {new_name}");
                self.notify_panels(cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not save project copy: {error}");
            }
        }
        cx.notify();
    }

    pub(crate) fn create_new_file(
        &mut self,
        kind: NewFileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let board = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                *self.shared.status.borrow_mut() = "Open a project before adding files.".to_owned();
                cx.notify();
                return;
            };
            session.info.board
        };
        if let Err(message) = check_new_file_board_compatibility(kind, board) {
            *self.shared.status.borrow_mut() = message;
            cx.notify();
            return;
        }
        let dialog_shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new("New File"),
            window,
            cx,
            move |window, cx| NewFileDialog::new(dialog_shell, main_window, kind, window, cx),
        );
    }

    pub(crate) fn create_module_testbench(
        &mut self,
        module: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_module_testbench_with_kind(module, NewFileKind::PythonTest, window, cx);
    }

    pub(crate) fn create_module_sv_testbench(
        &mut self,
        module: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_module_testbench_with_kind(module, NewFileKind::SystemVerilogTest, window, cx);
    }

    fn create_module_testbench_with_kind(
        &mut self,
        module: &str,
        kind: NewFileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shared.session.borrow().is_none() {
            *self.shared.status.borrow_mut() = "Open a project before adding files.".to_owned();
            cx.notify();
            return;
        }
        let Some(declaration) = find_module_declaration(&self.shared, module) else {
            *self.shared.status.borrow_mut() =
                format!("Could not find module `{module}` in the open project.");
            cx.notify();
            return;
        };
        let (contents, title, default_name) = match kind {
            NewFileKind::SystemVerilogTest => (
                system_verilog_testbench_template(&declaration),
                format!("New SystemVerilog testbench for {module}"),
                format!("{module}_tb"),
            ),
            _ => (
                python_testbench_template(&declaration),
                format!("New Python testbench for {module}"),
                format!("test_{module}"),
            ),
        };
        let dialog_shell = cx.entity().downgrade();
        let main_window = window.window_handle();
        self.open_dialog(
            AlchitryDialogOptions::new(title.clone()),
            window,
            cx,
            move |window, cx| {
                NewFileDialog::new_with_defaults(
                    dialog_shell,
                    main_window,
                    kind,
                    NewFileDialogDefaults {
                        title: Some(title),
                        default_name: Some(default_name),
                        contents: Some(contents),
                    },
                    window,
                    cx,
                )
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn create_named_project_file(
        &mut self,
        kind: NewFileKind,
        file_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.create_named_project_file_with_options(
            kind,
            file_name,
            None,
            matches!(kind, NewFileKind::Lucid | NewFileKind::SystemVerilog),
            window,
            cx,
        )
    }

    pub(crate) fn create_named_project_file_with_options(
        &mut self,
        kind: NewFileKind,
        file_name: &str,
        contents_override: Option<&str>,
        check_duplicate_module: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let name = self.validate_new_file_name_with_duplicate_check(
            kind,
            file_name,
            check_duplicate_module,
        )?;
        let Some((project_path, board)) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| (session.info.path.clone(), session.info.board))
        else {
            return Err("Open a project before adding files.".to_owned());
        };
        check_new_file_board_compatibility(kind, board)?;
        let relative = project_relative_file_path(kind, &name);
        let module_name = Path::new(&name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("new_module");
        let contents = contents_override.map(str::to_owned).unwrap_or_else(|| match kind {
            NewFileKind::Lucid => format!("module {module_name} () {{\n}}\n"),
            NewFileKind::SystemVerilog => format!(
                "module {module_name} (\n    input  logic clk,\n    input  logic rst\n);\n\nendmodule\n"
            ),
            NewFileKind::SystemVerilogHeader => {
                crate::windows::new_file::render_sv_header_template(&name)
            }
            NewFileKind::Acf => "// Pin and clock constraints\n".to_owned(),
            NewFileKind::Xdc => "# Xilinx Design Constraints\n".to_owned(),
            NewFileKind::Pcf => "# Physical Constraints File\n".to_owned(),
            NewFileKind::Sdc => "# Synopsys Design Constraints\n".to_owned(),
            NewFileKind::PythonTest => {
                "import cocotb\n\n\n@cocotb.test()\nasync def test_placeholder(dut):\n    assert dut is not None\n".to_owned()
            }
            NewFileKind::SystemVerilogTest => format!(
                "`timescale 1ns/1ps\n\nmodule {module_name};\n    initial begin\n        // TODO: add test stimulus and assertions\n        #10;\n        $finish;\n    end\nendmodule\n"
            ),
        });
        let path = create_project_file(&project_path, relative, kind, &contents)
            .map_err(|error| format!("Could not create project file: {error}"))?;
        *self.shared.status.borrow_mut() = format!("Created {}", path.display());
        self.refresh_project_preserving_overlays(window, cx, Some(path));
        cx.notify();
        Ok(())
    }

    pub(crate) fn add_library_components(
        &mut self,
        component_paths: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return Err("Open a project before adding components.".to_owned());
        };
        add_project_components(&project_path, component_paths)
            .map_err(|error| format!("Could not add components: {error}"))?;
        *self.shared.status.borrow_mut() = format!("Added {} components.", component_paths.len());
        self.refresh_project_preserving_overlays(window, cx, None);
        cx.notify();
        Ok(())
    }

    pub(crate) fn begin_import_files(
        &mut self,
        category_filter: Option<ImportFileCategory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let board = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                *self.shared.status.borrow_mut() =
                    "Open a project before importing files.".to_owned();
                cx.notify();
                return;
            };
            session.info.board
        };
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let paths =
                configure_import_file_dialog(AsyncFileDialog::new(), category_filter, board)
                    .pick_files()
                    .await
                    .map(|files| {
                        files
                            .into_iter()
                            .map(|file| file.path().to_path_buf())
                            .collect::<Vec<_>>()
                    });
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let Some(paths) = paths else {
                    return;
                };
                if paths.is_empty() {
                    return;
                }
                shell.import_files_from_paths(paths, category_filter, window, cx);
            });
        })
        .detach();
    }

    pub(crate) fn import_files_from_paths(
        &mut self,
        paths: Vec<PathBuf>,
        category_filter: Option<ImportFileCategory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            *self.shared.status.borrow_mut() = "Open a project before importing files.".to_owned();
            cx.notify();
            return;
        };

        let plan = match plan_project_file_imports(&project_path, &paths, category_filter) {
            Ok(plan) => plan,
            Err(error) => {
                let message = format!("Could not import files: {error}");
                *self.shared.status.borrow_mut() = message.clone();
                self.open_confirmation_dialog(
                    "Could Not Import Files",
                    ConfirmationPrompt::info(message, "OK"),
                    window,
                    cx,
                    |_, _, _, _| {},
                );
                cx.notify();
                return;
            }
        };

        let mut importable_paths = Vec::new();
        let mut conflict_names = Vec::new();
        let mut skipped_notes = Vec::new();

        for entry in plan.entries {
            match entry {
                ImportPlanEntry::ReadyToCopy { source, .. }
                | ImportPlanEntry::ReadyToRegisterInPlace { source, .. } => {
                    importable_paths.push(source);
                }
                ImportPlanEntry::Conflict {
                    source,
                    relative_path,
                    ..
                } => {
                    importable_paths.push(source);
                    conflict_names.push(display_file_name(&relative_path));
                }
                ImportPlanEntry::AlreadyRegistered { source, .. } => {
                    skipped_notes.push(format!(
                        "{}: already in project",
                        display_file_name(&source)
                    ));
                }
                ImportPlanEntry::Invalid { source, reason } => {
                    let name = display_file_name(&source);
                    if reason.contains(&name) {
                        skipped_notes.push(reason);
                    } else {
                        skipped_notes.push(format!("{name}: {reason}"));
                    }
                }
            }
        }

        if importable_paths.is_empty() {
            let message = if skipped_notes.len() == 1 {
                skipped_notes[0].clone()
            } else if !skipped_notes.is_empty() {
                format!(
                    "No files were imported:\n{}",
                    skipped_notes
                        .iter()
                        .map(|note| format!("• {note}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                )
            } else {
                "No files were imported.".to_owned()
            };
            *self.shared.status.borrow_mut() = if skipped_notes.len() == 1 {
                format!("Could not import file: {}", skipped_notes[0])
            } else {
                "No files were imported.".to_owned()
            };
            self.open_confirmation_dialog(
                "Could Not Import Files",
                ConfirmationPrompt::info(message, "OK"),
                window,
                cx,
                |_, _, _, _| {},
            );
            cx.notify();
            return;
        }

        if !conflict_names.is_empty() {
            let (title, message) = if conflict_names.len() == 1 {
                (
                    "File Already Exists",
                    format!(
                        "\"{}\" already exists in the project. Do you want to replace it?",
                        conflict_names[0]
                    ),
                )
            } else {
                (
                    "Files Already Exist",
                    format!(
                        "The following files already exist in the project:\n{}\n\nDo you want to replace them?",
                        conflict_names
                            .iter()
                            .map(|name| format!("• {name}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ),
                )
            };
            let project_revision = self.project_revision;
            self.open_confirmation_dialog(
                title,
                ConfirmationPrompt::new(message, "Replace", "Cancel").destructive(),
                window,
                cx,
                move |shell, confirmed, window, cx| {
                    if shell.project_revision == project_revision && confirmed {
                        shell.execute_import_files(
                            project_path,
                            importable_paths,
                            ImportFileOptions {
                                category_filter,
                                conflict_policy: ImportConflictPolicy::Overwrite,
                            },
                            skipped_notes,
                            window,
                            cx,
                        );
                    }
                },
            );
            cx.notify();
            return;
        }

        self.execute_import_files(
            project_path,
            importable_paths,
            ImportFileOptions {
                category_filter,
                conflict_policy: ImportConflictPolicy::Error,
            },
            skipped_notes,
            window,
            cx,
        );
    }

    fn execute_import_files(
        &mut self,
        project_path: PathBuf,
        paths: Vec<PathBuf>,
        options: ImportFileOptions,
        skipped_notes: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match import_project_files(&project_path, &paths, options) {
            Ok(imported) => {
                if imported.is_empty() {
                    *self.shared.status.borrow_mut() = "No files were imported.".to_owned();
                    cx.notify();
                    return;
                }
                let focus_path = imported.first().map(|item| item.path.clone());
                let overwritten_paths: Vec<PathBuf> = imported
                    .iter()
                    .filter(|item| item.disposition == ImportedFileDisposition::Overwritten)
                    .map(|item| item.path.clone())
                    .collect();
                let base_status = if imported.len() == 1 {
                    format!("Imported {}", display_file_name(&imported[0].path))
                } else {
                    format!("Imported {} files", imported.len())
                };
                *self.shared.status.borrow_mut() = if skipped_notes.is_empty() {
                    base_status
                } else {
                    format!("{base_status} ({} skipped)", skipped_notes.len())
                };
                self.refresh_project_with_changes_and_replaced(
                    window,
                    cx,
                    focus_path,
                    None,
                    None,
                    &overwritten_paths,
                );
                if !skipped_notes.is_empty() {
                    let message = format!(
                        "The following files were skipped:\n{}",
                        skipped_notes
                            .iter()
                            .map(|note| format!("• {note}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                    self.open_confirmation_dialog(
                        "Some Files Were Skipped",
                        ConfirmationPrompt::info(message, "OK"),
                        window,
                        cx,
                        |_, _, _, _| {},
                    );
                }
            }
            Err(error) => {
                let message = format!("Could not import files: {error}");
                *self.shared.status.borrow_mut() = message.clone();
                self.open_confirmation_dialog(
                    "Could Not Import Files",
                    ConfirmationPrompt::info(message, "OK"),
                    window,
                    cx,
                    |_, _, _, _| {},
                );
            }
        }
        cx.notify();
    }

    pub(crate) fn validate_new_file_name_with_duplicate_check(
        &self,
        kind: NewFileKind,
        file_name: &str,
        check_duplicate_module: bool,
    ) -> Result<String, String> {
        let name = normalize_new_file_name(file_name, kind)?;
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return Err("Open a project before adding files.".to_owned());
        };
        let relative = project_relative_file_path(kind, &name);
        if project_path
            .parent()
            .is_some_and(|root| root.join(&relative).exists())
        {
            return Err(format!("A file named '{name}' already exists."));
        }
        let module_name = Path::new(&name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("new_module");
        if check_duplicate_module
            && matches!(kind, NewFileKind::Lucid | NewFileKind::SystemVerilog)
            && self
                .shared
                .documents
                .borrow()
                .iter()
                .any(|document| match document.language {
                    Language::Lucid => declared_module_names(&document.text)
                        .iter()
                        .any(|name| name == module_name),
                    Language::SystemVerilog => {
                        alchitry_project::extract_module_names(&document.path, &document.text)
                            .iter()
                            .any(|name| name == module_name)
                    }
                    _ => false,
                })
        {
            return Err(format!(
                "A module named '{module_name}' already exists in the project."
            ));
        }
        Ok(name)
    }

    pub(crate) fn start_rename_file(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if doc.read_only {
            *self.shared.status.borrow_mut() =
                "Read-only component files cannot be renamed.".to_owned();
            cx.notify();
            return;
        }
        if doc.external_state == ExternalFileState::DeletedOnDisk {
            *self.shared.status.borrow_mut() =
                "Missing files cannot be renamed until restored.".to_owned();
            cx.notify();
            return;
        }
        let current_name = doc
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        self.rename_target_file = Some(file);
        self.rename_error = None;
        self.rename_scroll.reset_to_origin();
        self.rename_input.update(cx, |input, cx| {
            input.set_value(current_name, window, cx);
        });
        self.rename_input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn submit_rename_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.rename_target_file else {
            return;
        };
        let new_name = self.rename_input.read(cx).value().to_string();
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            self.rename_target_file = None;
            cx.notify();
            return;
        };
        let Some(old_path) = self
            .shared
            .documents
            .borrow()
            .get(file)
            .map(|doc| doc.path.clone())
        else {
            self.rename_target_file = None;
            cx.notify();
            return;
        };
        match rename_project_file(&project_path, &old_path, &new_name) {
            Ok(new_path) => {
                *self.shared.status.borrow_mut() = format!("Renamed to {}", new_path.display());
                self.rename_target_file = None;
                self.rename_error = None;
                self.refresh_project_with_changes(
                    window,
                    cx,
                    Some(new_path.clone()),
                    Some((old_path, new_path)),
                    None,
                );
            }
            Err(error) => {
                self.rename_error = Some(format!("Could not rename file: {error}"));
            }
        }
        cx.notify();
    }

    pub(in crate::workspace) fn cancel_rename_file(&mut self, cx: &mut Context<Self>) {
        self.rename_target_file = None;
        self.rename_error = None;
        cx.notify();
    }

    pub(crate) fn request_delete_file(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return;
        };
        let file_name = doc
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| doc.path.display().to_string());
        let project_root = project_path.parent();
        let is_deleted_on_disk = doc.external_state == ExternalFileState::DeletedOnDisk;
        let deletes_from_disk = !doc.read_only
            && !is_deleted_on_disk
            && project_root.is_some_and(|root| doc.path.starts_with(root));
        let (title, message, confirm_label) = if deletes_from_disk {
            (
                "Delete project file",
                format!("Delete `{file_name}` from the project and disk?"),
                "Delete",
            )
        } else {
            (
                "Remove project file",
                format!("Remove `{file_name}` from the project?"),
                "Remove",
            )
        };
        let project_revision = self.project_revision;
        let target_path = doc.path;
        self.open_confirmation_dialog(
            title,
            ConfirmationPrompt::new(message, confirm_label, "Cancel").destructive(),
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if shell.project_revision == project_revision && confirmed {
                    if is_deleted_on_disk {
                        shell.finish_close_editor_panels_for_files(&[file], window, cx);
                        shell.remove_deleted_files_from_project(&[file], window, cx);
                    } else {
                        shell.delete_project_file_path(project_path, target_path, window, cx);
                    }
                }
            },
        );
    }

    pub(crate) fn delete_project_file_path(
        &mut self,
        project_path: PathBuf,
        target_path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match delete_project_file(&project_path, &target_path) {
            Ok(()) => {
                *self.shared.status.borrow_mut() = format!("Removed {}", target_path.display());
                self.refresh_project_with_changes(window, cx, None, None, Some(target_path));
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not remove file: {error}");
            }
        }
        cx.notify();
    }

    pub(crate) fn prompt_read_only_file(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if !doc.read_only {
            return;
        }
        let file_name = display_file_name(&doc.path);
        if doc.role == FileRole::Library {
            let project_revision = self.project_revision;
            self.open_confirmation_dialog(
                "Read-Only File",
                ConfirmationPrompt::new(
                    format!(
                        "\"{file_name}\" is a read-only component file. Would you like to make a local editable copy in this project? The read-only component will be removed from the project."
                    ),
                    "Make Local Copy",
                    "Cancel",
                ),
                window,
                cx,
                move |shell, confirmed, window, cx| {
                    if shell.project_revision == project_revision && confirmed {
                        shell.copy_component_file_to_project(file, window, cx);
                    }
                },
            );
        } else {
            let message = match doc.role {
                FileRole::IpStub => format!(
                    "\"{file_name}\" is a read-only IP core stub file and cannot be edited."
                ),
                FileRole::Primitive => format!(
                    "\"{file_name}\" is a read-only primitive definition file and cannot be edited."
                ),
                _ => format!("\"{file_name}\" is read-only and cannot be edited."),
            };
            self.open_confirmation_dialog(
                "Read-Only File",
                ConfirmationPrompt::info(message, "OK"),
                window,
                cx,
                |_, _, _, _| {},
            );
        }
    }

    fn copy_component_file_to_project(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if doc.role != FileRole::Library {
            return;
        }
        let Some(project_path) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            return;
        };
        let editor_state = self
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == file)
            .map(|entry| {
                let state = entry.panel.read(cx).editor.read(cx);
                let selected = state.selected_range();
                let reversed = selected.start != selected.end && state.cursor() == selected.start;
                (selected, reversed, state.scroll_y_f64())
            });
        let old_path = doc.path.clone();
        match copy_component_to_project(&project_path, &old_path, &doc.text) {
            Ok(local_path) => {
                *self.shared.status.borrow_mut() =
                    format!("Created editable copy {}", local_path.display());
                self.refresh_project_with_changes(
                    window,
                    cx,
                    Some(local_path.clone()),
                    Some((old_path, local_path.clone())),
                    None,
                );
                if let Some((selected, reversed, scroll_y)) = editor_state
                    && let Some(new_panel) = self.editor_panels.iter().find(|entry| {
                        let id = entry.panel.read(cx).file;
                        self.shared
                            .documents
                            .borrow()
                            .get(id)
                            .is_some_and(|document| document.path == local_path)
                    })
                {
                    let new_editor = new_panel.panel.read(cx).editor.clone();
                    new_editor.update(cx, |state, cx| {
                        let len = state.text().len();
                        let clamped = selected.start.min(len)..selected.end.min(len);
                        state.set_selected_range_with_direction(clamped, reversed, cx);
                        state.set_scroll_y_f64(scroll_y, cx);
                    });
                }
            }
            Err(error) => {
                let message = format!("Could not make local copy: {error}");
                *self.shared.status.borrow_mut() = message.clone();
                self.open_confirmation_dialog(
                    "Could Not Make Local Copy",
                    ConfirmationPrompt::info(message, "OK"),
                    window,
                    cx,
                    |_, _, _, _| {},
                );
            }
        }
        cx.notify();
    }

    pub(in crate::workspace) fn refresh_project_preserving_overlays(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        newly_created: Option<PathBuf>,
    ) {
        self.refresh_project_with_changes(window, cx, newly_created, None, None);
    }

    pub(in crate::workspace) fn refresh_project_with_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        focus_path: Option<PathBuf>,
        renamed: Option<(PathBuf, PathBuf)>,
        removed: Option<PathBuf>,
    ) -> bool {
        self.refresh_project_with_changes_and_replaced(
            window,
            cx,
            focus_path,
            renamed,
            removed,
            &[],
        )
    }

    fn refresh_project_with_changes_and_replaced(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        focus_path: Option<PathBuf>,
        renamed: Option<(PathBuf, PathBuf)>,
        removed: Option<PathBuf>,
        replaced: &[PathBuf],
    ) -> bool {
        self.prune_closed_editor_panels(cx);
        let remap_path = |path: PathBuf| -> Option<PathBuf> {
            if removed
                .as_ref()
                .is_some_and(|removed_path| *removed_path == path)
            {
                return None;
            }
            if let Some((old_path, new_path)) = &renamed
                && *old_path == path
            {
                return Some(new_path.clone());
            }
            Some(path)
        };
        let is_replaced = |path: &Path| -> bool {
            replaced
                .iter()
                .any(|replaced_path| paths_match(replaced_path, path))
        };
        let (project_path, overlays, open_paths, active_path) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return false;
            };
            let overlays = self
                .shared
                .documents
                .borrow()
                .iter()
                .filter(|document| document.dirty && !is_replaced(&document.path))
                .filter_map(|document| {
                    let path = remap_path(document.path.clone())?;
                    Some(DocumentOverlay {
                        path,
                        text: document.text.clone(),
                        role: document.role,
                    })
                })
                .collect::<Vec<_>>();
            let documents = self.shared.documents.borrow();
            let mut open_paths = Vec::<PathBuf>::new();
            for entry in &self.editor_panels {
                let file_id = entry.panel.read(cx).file;
                if let Some(document) = documents.get(file_id)
                    && let Some(mapped) = remap_path(document.path.clone())
                    && !open_paths
                        .iter()
                        .any(|existing| paths_match(existing, &mapped))
                {
                    open_paths.push(mapped);
                }
            }
            let active_path = focus_path.clone().or_else(|| {
                self.shared.active_file.borrow().and_then(|id| {
                    documents
                        .get(id)
                        .and_then(|document| remap_path(document.path.clone()))
                })
            });
            if let Some(path) = focus_path.as_ref()
                && !open_paths
                    .iter()
                    .any(|existing| paths_match(existing, path))
            {
                open_paths.push(path.clone());
            }
            (session.info.path.clone(), overlays, open_paths, active_path)
        };
        let library = self.settings_store.settings().component_library();
        let session = match ProjectSession::open_with_overlays_and_library(
            project_path,
            overlays,
            &library,
        ) {
            Ok(session) => session,
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not refresh project: {error}");
                return false;
            }
        };
        self.set_session_with_initial(session, false, window, cx);
        if !open_paths.is_empty() {
            let ids = open_paths
                .iter()
                .filter_map(|path| {
                    self.shared
                        .documents
                        .borrow()
                        .iter()
                        .find(|document| paths_match(&document.path, path))
                        .map(|document| document.id)
                })
                .collect::<Vec<_>>();
            let active = active_path.and_then(|path| {
                self.shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| paths_match(&document.path, &path))
                    .map(|document| document.id)
            });
            for id in ids {
                self.open_file(id, window, cx);
            }
            if let Some(active) = active {
                self.open_file(active, window, cx);
            }
        }
        self.notify_panels(cx);
        true
    }
}

fn paths_match(left: &Path, right: &Path) -> bool {
    left == right
        || left
            .canonicalize()
            .ok()
            .zip(right.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
}

fn configure_import_file_dialog(
    dialog: AsyncFileDialog,
    category_filter: Option<ImportFileCategory>,
    board: Option<Board>,
) -> AsyncFileDialog {
    let source_extensions: &[&str] = &["luc", "sv", "v", "svh", "vh"];
    let constraint_extensions: &[&str] = match board.map(Board::family) {
        Some(FpgaFamily::Artix7) => &["acf", "xdc"],
        Some(FpgaFamily::Ice40) => &["acf", "pcf", "sdc"],
        None => &["acf", "xdc", "pcf", "sdc"],
    };

    match category_filter {
        Some(ImportFileCategory::Source) => dialog
            .set_title("Import Source Files")
            .add_filter("Source Files", source_extensions)
            .add_filter("Lucid Files", &["luc"])
            .add_filter("SystemVerilog / Verilog Files", &["sv", "v", "svh", "vh"]),
        Some(ImportFileCategory::Constraint) => {
            let dialog = dialog
                .set_title("Import Constraint Files")
                .add_filter("Constraint Files", constraint_extensions)
                .add_filter("ACF Constraint Files", &["acf"]);
            match board.map(Board::family) {
                Some(FpgaFamily::Artix7) => dialog.add_filter("XDC Constraint Files", &["xdc"]),
                Some(FpgaFamily::Ice40) => {
                    dialog.add_filter("PCF / SDC Constraint Files", &["pcf", "sdc"])
                }
                None => dialog
                    .add_filter("XDC Constraint Files", &["xdc"])
                    .add_filter("PCF / SDC Constraint Files", &["pcf", "sdc"]),
            }
        }
        None => {
            let all_extensions: &[&str] = match board.map(Board::family) {
                Some(FpgaFamily::Artix7) => &["luc", "sv", "v", "svh", "vh", "acf", "xdc"],
                Some(FpgaFamily::Ice40) => &["luc", "sv", "v", "svh", "vh", "acf", "pcf", "sdc"],
                None => &["luc", "sv", "v", "svh", "vh", "acf", "xdc", "pcf", "sdc"],
            };
            dialog
                .set_title("Import Source / Constraint Files")
                .add_filter("Source & Constraint Files", all_extensions)
                .add_filter("Source Files", source_extensions)
                .add_filter("Constraint Files", constraint_extensions)
        }
    }
}

fn normalize_new_file_name(value: &str, kind: NewFileKind) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Err("Enter a file name.".to_owned());
    }
    if value.contains(['/', '\\']) || value.contains([':', '<', '>', '"', '|', '?', '*']) {
        return Err("Enter a file name without path separators or reserved characters.".to_owned());
    }
    if value.ends_with(['.', ' ']) || value.chars().any(char::is_control) {
        return Err("File names cannot end with a dot or space.".to_owned());
    }
    let default_extension = kind.extension();
    let allows_verilog = matches!(
        kind,
        NewFileKind::SystemVerilog | NewFileKind::SystemVerilogTest
    );
    let allows_verilog_header = kind == NewFileKind::SystemVerilogHeader;
    let (stem, extension) = match value.rsplit_once('.') {
        Some((stem, supplied_extension))
            if supplied_extension.eq_ignore_ascii_case(default_extension) =>
        {
            (stem, default_extension)
        }
        Some((stem, supplied_extension))
            if allows_verilog && supplied_extension.eq_ignore_ascii_case("v") =>
        {
            (stem, "v")
        }
        Some((stem, supplied_extension))
            if allows_verilog_header && supplied_extension.eq_ignore_ascii_case("vh") =>
        {
            (stem, "vh")
        }
        Some((_, supplied_extension)) if !supplied_extension.is_empty() => {
            if allows_verilog {
                return Err("This file type requires the .sv or .v extension.".to_owned());
            }
            if allows_verilog_header {
                return Err("This file type requires the .svh or .vh extension.".to_owned());
            }
            return Err(format!(
                "This file type requires the .{default_extension} extension."
            ));
        }
        _ => (value, default_extension),
    };
    if stem.is_empty()
        || !stem
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_')
        || stem
            .chars()
            .next()
            .is_some_and(|character| !character.is_ascii_alphabetic() && character != '_')
    {
        return Err("Use a name starting with a letter or underscore, followed by letters, digits, or underscores.".to_owned());
    }
    if matches!(kind, NewFileKind::Lucid)
        && !stem
            .chars()
            .next()
            .is_some_and(|character| character.is_ascii_lowercase())
    {
        return Err("Lucid module names must start with a lowercase letter.".to_owned());
    }
    if matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    ) {
        return Err("This name is reserved by Windows.".to_owned());
    }
    Ok(format!("{stem}.{extension}"))
}

fn declared_module_names(text: &str) -> Vec<String> {
    fn is_start(byte: u8) -> bool {
        byte.is_ascii_alphabetic() || byte == b'_'
    }
    fn is_character(byte: u8) -> bool {
        byte.is_ascii_alphanumeric() || byte == b'_'
    }

    let bytes = text.as_bytes();
    let mut names = Vec::new();
    let mut previous = None;
    let mut index = 0;
    while index < bytes.len() {
        match (bytes[index], bytes.get(index + 1)) {
            (b'/', Some(b'/')) => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                previous = None;
            }
            (b'/', Some(b'*')) => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
                previous = None;
            }
            (b'"', _) => {
                index += 1;
                while index < bytes.len() {
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
                previous = None;
            }
            _ if is_start(bytes[index]) => {
                let start = index;
                while index < bytes.len() && is_character(bytes[index]) {
                    index += 1;
                }
                let word = &text[start..index];
                match previous {
                    Some("module") => {
                        names.push(word.to_owned());
                        previous = None;
                    }
                    _ => previous = Some(word),
                }
            }
            _ => index += 1,
        }
    }
    names
}

fn check_new_file_board_compatibility(
    kind: NewFileKind,
    board: Option<Board>,
) -> Result<(), String> {
    let Some(board) = board else {
        return Ok(());
    };
    match (kind, board.family()) {
        (NewFileKind::Xdc, FpgaFamily::Ice40) => {
            Err("XDC constraint files are only supported on Xilinx boards.".to_owned())
        }
        (NewFileKind::Pcf, FpgaFamily::Artix7) => {
            Err("PCF constraint files are only supported on Lattice boards.".to_owned())
        }
        (NewFileKind::Sdc, FpgaFamily::Artix7) => {
            Err("SDC constraint files are only supported on Lattice boards.".to_owned())
        }
        _ => Ok(()),
    }
}

fn project_relative_file_path(kind: NewFileKind, name: &str) -> PathBuf {
    Path::new(kind.default_folder()).join(name)
}

fn display_file_name(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("alchitry-component:/")
        && let Some(name) = rest.rsplit(['/', '\\']).next()
        && !name.is_empty()
    {
        return name.to_owned();
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.display().to_string())
}

pub(crate) fn module_names_in_document(document: &DocumentModel) -> Vec<String> {
    module_declarations(document.language, &document.path, &document.text)
        .into_iter()
        .map(|module| module.name)
        .collect()
}

pub(crate) fn find_module_declaration(
    shared: &SharedWorkspace,
    name: &str,
) -> Option<ModuleDeclaration> {
    let documents = shared.documents.borrow();
    if let Some(found) = documents.iter().find_map(|document| {
        if document.role == FileRole::Test || document.language != Language::Lucid {
            return None;
        }
        module_declarations(document.language, &document.path, &document.text)
            .into_iter()
            .find(|module| module.name == name)
    }) {
        return Some(found);
    }

    let mut sv_sources = Vec::new();
    let mut sv_headers = Vec::new();
    for (idx, doc) in documents.iter().enumerate() {
        if doc.role == FileRole::Test || doc.role == FileRole::Primitive {
            continue;
        }
        match doc.language {
            Language::SystemVerilog => sv_sources.push(alchitry_project::SvSource {
                file: alchitry_diagnostics::FileId(idx as u32),
                path: doc.path.clone(),
                text: doc.text.clone(),
            }),
            Language::SystemVerilogHeader => sv_headers.push(alchitry_project::SvSource {
                file: alchitry_diagnostics::FileId(idx as u32),
                path: doc.path.clone(),
                text: doc.text.clone(),
            }),
            _ => {}
        }
    }
    alchitry_project::find_sv_module_declaration(&sv_sources, &sv_headers, name)
}

fn open_project_initial_directory(
    current_project_file: Option<&Path>,
    fallback_workspace: &Path,
) -> Option<PathBuf> {
    let from_project = current_project_file.and_then(|alp_path| {
        let project_dir = alp_path.parent()?;
        project_dir
            .parent()
            .filter(|parent| parent.is_dir())
            .or_else(|| project_dir.is_dir().then_some(project_dir))
            .map(Path::to_path_buf)
    });
    from_project.or_else(|| {
        fallback_workspace
            .is_dir()
            .then(|| fallback_workspace.to_path_buf())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        check_new_file_board_compatibility, declared_module_names, normalize_new_file_name,
        project_relative_file_path,
    };
    use alchitry_boards::Board;
    use alchitry_project::NewFileKind;
    use std::path::Path;

    #[test]
    fn new_file_names_are_validated_and_receive_the_kind_extension() {
        assert_eq!(
            normalize_new_file_name("counter", NewFileKind::Lucid).unwrap(),
            "counter.luc"
        );
        assert!(normalize_new_file_name("Counter", NewFileKind::Lucid).is_err());
        assert!(normalize_new_file_name("_counter", NewFileKind::Lucid).is_err());
        assert!(normalize_new_file_name("Counter", NewFileKind::SystemVerilog).is_ok());
        assert_eq!(
            normalize_new_file_name("counter.sv", NewFileKind::SystemVerilog).unwrap(),
            "counter.sv"
        );
        assert_eq!(
            normalize_new_file_name("counter.v", NewFileKind::SystemVerilog).unwrap(),
            "counter.v"
        );
        assert_eq!(
            normalize_new_file_name("counter_tb", NewFileKind::SystemVerilogTest).unwrap(),
            "counter_tb.sv"
        );
        assert_eq!(
            normalize_new_file_name("counter_tb.v", NewFileKind::SystemVerilogTest).unwrap(),
            "counter_tb.v"
        );
        assert!(normalize_new_file_name("counter_tb.py", NewFileKind::SystemVerilogTest).is_err());
        assert_eq!(
            normalize_new_file_name("pins", NewFileKind::Xdc).unwrap(),
            "pins.xdc"
        );
        assert_eq!(
            normalize_new_file_name("pins.pcf", NewFileKind::Pcf).unwrap(),
            "pins.pcf"
        );
        assert_eq!(
            normalize_new_file_name("timing", NewFileKind::Sdc).unwrap(),
            "timing.sdc"
        );
        assert!(normalize_new_file_name("pins.pcf", NewFileKind::Xdc).is_err());
        assert!(normalize_new_file_name("", NewFileKind::Acf).is_err());
        assert!(normalize_new_file_name("../bad", NewFileKind::Lucid).is_err());
        assert!(normalize_new_file_name("9bad", NewFileKind::SystemVerilog).is_err());
        assert!(normalize_new_file_name("bad.txt", NewFileKind::Acf).is_err());
        assert!(normalize_new_file_name("CON", NewFileKind::PythonTest).is_err());
    }

    #[test]
    fn native_constraint_creation_enforces_board_family_compatibility() {
        assert!(check_new_file_board_compatibility(NewFileKind::Xdc, Some(Board::Au)).is_ok());
        assert!(check_new_file_board_compatibility(NewFileKind::Xdc, Some(Board::Cu)).is_err());
        assert!(check_new_file_board_compatibility(NewFileKind::Pcf, Some(Board::Cu)).is_ok());
        assert!(check_new_file_board_compatibility(NewFileKind::Pcf, Some(Board::Au)).is_err());
        assert!(check_new_file_board_compatibility(NewFileKind::Sdc, Some(Board::CuV2)).is_ok());
        assert!(
            check_new_file_board_compatibility(NewFileKind::Sdc, Some(Board::AuV2T35)).is_err()
        );
        assert!(check_new_file_board_compatibility(NewFileKind::Acf, Some(Board::Au)).is_ok());
        assert!(check_new_file_board_compatibility(NewFileKind::Acf, Some(Board::Cu)).is_ok());
    }

    #[test]
    fn declared_module_names_skips_comments_and_strings() {
        let text =
            "// module commented_out\nmodule real_name (input clk) {\n    /* module hidden */\n}\n";
        assert_eq!(declared_module_names(text), vec!["real_name".to_owned()]);
        assert!(declared_module_names("module \"hidden\" (input clk) {}").is_empty());
    }

    #[test]
    fn new_files_use_the_folder_for_their_project_role() {
        assert_eq!(
            project_relative_file_path(NewFileKind::Lucid, "module.luc"),
            Path::new("source/module.luc")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::Acf, "board.acf"),
            Path::new("constraint/board.acf")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::Xdc, "board.xdc"),
            Path::new("constraint/board.xdc")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::Pcf, "board.pcf"),
            Path::new("constraint/board.pcf")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::Sdc, "timing.sdc"),
            Path::new("constraint/timing.sdc")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::PythonTest, "test.py"),
            Path::new("tests/test.py")
        );
        assert_eq!(
            project_relative_file_path(NewFileKind::SystemVerilogTest, "counter_tb.sv"),
            Path::new("tests/counter_tb.sv")
        );
    }

    #[test]
    fn open_project_initial_directory_starts_one_level_above_current_project() {
        let root =
            std::env::temp_dir().join(format!("alchitry-open-dir-test-{}", std::process::id()));
        let projects_root = root.join("alchitry");
        let project_dir = projects_root.join("project");
        let fallback_dir = root.join("fallback");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::create_dir_all(&fallback_dir).unwrap();

        let alp_path = project_dir.join("project.alp");
        assert_eq!(
            super::open_project_initial_directory(Some(&alp_path), &fallback_dir),
            Some(projects_root.clone())
        );
        assert_eq!(
            super::open_project_initial_directory(None, &fallback_dir),
            Some(fallback_dir.clone())
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
