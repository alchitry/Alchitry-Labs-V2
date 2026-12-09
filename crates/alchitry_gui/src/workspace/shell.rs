use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
};

use crate::{document::DocumentStore, jobs::JobControl, language, project::ProjectSession};
use alchitry_library::{Template, list_templates};
use alchitry_project::NewFileKind;
use gpui_kit::{
    base::StyledExt,
    component::{
        ActiveTheme, Icon, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        dock::{DockArea, DockLayout, DockSkin, panel_handle},
        input::{Input, InputState},
        menu::DropdownMenu,
    },
    *,
};
use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use super::{
    DocumentChanged, EditorPanel, OutputPanel, ProjectPanel, ProjectSummaryPanel, SharedWorkspace,
    SplitOrientation,
};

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
        CancelJob,
        DarkTheme,
        LightTheme
    ]
);

pub(crate) struct WorkspaceShell {
    pub(crate) dock_area: Entity<DockArea>,
    pub(crate) _dock_skin: Rc<DockSkin>,
    pub(crate) project_panel: Entity<ProjectPanel>,
    pub(crate) editor_panel: Entity<EditorPanel>,
    pub(crate) summary_panel: Entity<ProjectSummaryPanel>,
    pub(crate) output_panel: Entity<OutputPanel>,
    pub(crate) shared: SharedWorkspace,
    pub(crate) templates: Vec<Template>,
    pub(crate) selected_template: usize,
    pub(crate) selected_board: usize,
    pub(crate) name_input: Entity<InputState>,
    pub(crate) destination_parent: Option<PathBuf>,
    pub(crate) show_create_project: bool,
    pub(crate) template_error: Option<String>,
    pub(crate) _editor_subscription: Subscription,
    pub(crate) active_job: Option<JobControl>,
}

impl WorkspaceShell {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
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
        let workspace = DockLayout::h_split()
            .child(
                DockLayout::tabs().panel_view(panel_handle(project_panel.clone()), cx),
                Some(px(260.)),
            )
            .child(
                DockLayout::tabs()
                    .panel_view(panel_handle(editor_panel.clone()), cx)
                    .panel_view(panel_handle(summary_panel.clone()), cx),
                None,
            );
        let layout = DockLayout::v_split().child(workspace, None).child(
            DockLayout::tabs().panel_view(panel_handle(output_panel.clone()), cx),
            Some(px(220.)),
        );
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

    pub(super) fn notify_panels(&self, cx: &mut Context<Self>) {
        self.project_panel.update(cx, |_, cx| cx.notify());
        self.editor_panel.update(cx, |_, cx| cx.notify());
        self.summary_panel.update(cx, |_, cx| cx.notify());
        self.output_panel.update(cx, |_, cx| cx.notify());
    }

    pub(super) fn save_all(&mut self, cx: &mut Context<Self>) {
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

    pub(super) fn confirm_unsaved_changes(
        &mut self,
        operation: &str,
        cx: &mut Context<Self>,
    ) -> bool {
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

    pub(crate) fn set_session(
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
                    .text_color(cx.theme().muted_foreground)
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
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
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
            .on_action(cx.listener(|_, _: &DarkTheme, _, cx| {
                language::theme::LabsTheme::dark().apply(cx);
                cx.refresh_windows();
            }))
            .on_action(cx.listener(|_, _: &LightTheme, _, cx| {
                language::theme::LabsTheme::light().apply(cx);
                cx.refresh_windows();
            }))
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
                                    .icon(Icon::default().path("alchitry/icons/menu.svg"))
                                    .dropdown_menu(|menu, _, _| {
                                        menu.menu("New Project", Box::new(NewProject))
                                            .menu("Open Project", Box::new(OpenProject))
                                            .menu("Save Files", Box::new(SaveFiles))
                                            .menu("Save Project As", Box::new(SaveProjectCopy))
                                            .separator()
                                            .menu("New Lucid File", Box::new(NewLucidFile))
                                            .menu(
                                                "New SystemVerilog File",
                                                Box::new(NewSystemVerilogFile),
                                            )
                                            .menu("New ACF File", Box::new(NewAcfFile))
                                            .menu(
                                                "New Python Testbench",
                                                Box::new(NewPythonTestbench),
                                            )
                                            .separator()
                                            .menu("Dark Theme", Box::new(DarkTheme))
                                            .menu("Light Theme", Box::new(LightTheme))
                                    }),
                            )
                            .child(svg().path("alchitry/icons/alchitry_icon.svg").size(px(20.)))
                            .child(div().text_sm().font_semibold().child("Alchitry Labs"))
                            .child(div().flex_1())
                            .child(
                                Button::new("save-files")
                                    .ghost()
                                    .small()
                                    .icon(Icon::default().path("alchitry/icons/save.svg"))
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| this.save_all(cx))),
                            )
                            .child(
                                Button::new("build-project")
                                    .ghost()
                                    .small()
                                    .icon(Icon::default().path("alchitry/icons/build.svg"))
                                    .label("Build")
                                    .on_click(cx.listener(|this, _, _, cx| this.start_build(cx))),
                            )
                            .child(
                                Button::new("run-simulation")
                                    .ghost()
                                    .small()
                                    .icon(Icon::default().path("alchitry/icons/simulate.svg"))
                                    .label("Run")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.start_simulation(cx)),
                                    ),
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
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.close_editor_split(cx)),
                                    ),
                            )
                            .child(
                                Button::new("open-project")
                                    .ghost()
                                    .small()
                                    .icon(Icon::default().path("alchitry/icons/open.svg"))
                                    .label("Open")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_project(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("new-project")
                                    .ghost()
                                    .small()
                                    .icon(Icon::default().path("alchitry/icons/add.svg"))
                                    .label("New")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.begin_create_project(window, cx)
                                    })),
                            ),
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
                    .bg(cx.theme().status_bar)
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

pub(crate) fn run() {
    application()
        .with_assets(language::theme::LabsAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            language::theme::LabsTheme::dark().apply(cx);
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
