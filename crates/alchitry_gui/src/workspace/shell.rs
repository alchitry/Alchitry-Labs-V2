use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use crate::{
    document::DocumentStore, jobs::JobControl, language, project::ProjectSession,
    settings::SettingsStore,
};
use alchitry_diagnostics::FileId;
use alchitry_library::{Template, list_templates};
use alchitry_project::NewFileKind;
use gpui_kit::{
    base::{Placement, StyledExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        dock::{
            DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, InsertTarget, NodeId,
            PanelId, PanelStyle, panel_handle,
        },
        input::{Input, InputState},
        menu::DropdownMenu,
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    },
    *,
};
use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};

use super::{
    AlchitryDockRenderer, DocumentChanged, EditorTabPanel, EmptyEditorPanel, OutputPanel,
    ProjectPanel, ProjectSummaryPanel, SharedWorkspace, SplitOrientation,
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
        OpenSettings,
        FormatDocument,
        DarkTheme,
        LightTheme
    ]
);

pub(crate) struct EditorTabEntry {
    pub(crate) panel: Entity<EditorTabPanel>,
    _subscription: Subscription,
}

pub(crate) struct WorkspaceShell {
    pub(crate) dock_area: Entity<DockArea>,
    pub(crate) _dock_skin: Rc<DockSkin>,
    pub(crate) output_dock_area: Entity<DockArea>,
    pub(crate) _output_dock_skin: Rc<DockSkin>,
    pub(crate) horizontal_resizable: Entity<ResizableState>,
    pub(crate) vertical_resizable: Entity<ResizableState>,
    pub(crate) project_panel: Entity<ProjectPanel>,
    pub(crate) empty_editor_panel: Entity<EmptyEditorPanel>,
    pub(crate) editor_panels: Vec<EditorTabEntry>,
    pub(crate) summary_panel: Entity<ProjectSummaryPanel>,
    pub(crate) output_panel: Entity<OutputPanel>,
    pub(crate) shared: SharedWorkspace,
    pub(crate) templates: Vec<Template>,
    pub(crate) selected_template: usize,
    pub(crate) selected_board: usize,
    pub(crate) name_input: Entity<InputState>,
    pub(crate) new_file_name_input: Entity<InputState>,
    pub(crate) destination_parent: Option<PathBuf>,
    pub(crate) show_create_project: bool,
    pub(crate) new_file_kind: Option<NewFileKind>,
    pub(crate) new_file_error: Option<String>,
    pub(crate) rename_target_file: Option<FileId>,
    pub(crate) rename_input: Entity<InputState>,
    pub(crate) rename_error: Option<String>,
    pub(crate) show_settings: bool,
    pub(crate) settings_error: Option<String>,
    pub(crate) settings_store: SettingsStore,
    pub(crate) vivado_path_input: Entity<InputState>,
    pub(crate) icecube_path_input: Entity<InputState>,
    pub(crate) icecube_license_input: Entity<InputState>,
    pub(crate) tclsh_path_input: Entity<InputState>,
    pub(crate) template_error: Option<String>,
    pub(crate) _dock_subscription: Subscription,
    pub(crate) active_job: Option<JobControl>,
    pub(crate) pending_dialog: Option<u64>,
    pub(crate) next_dialog_id: u64,
    pub(crate) project_revision: u64,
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
            diagnostics: Rc::new(RefCell::new(Vec::new())),
            status: Rc::new(RefCell::new("Ready".to_owned())),
            job_output: Rc::new(RefCell::new(Vec::new())),
        };
        let shell_weak = cx.entity().downgrade();
        let project_panel =
            cx.new(|cx| ProjectPanel::new(cx.focus_handle(), shared.clone(), shell_weak));
        let empty_editor_panel = cx.new(|cx| EmptyEditorPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
        });
        let summary_panel = cx.new(|cx| ProjectSummaryPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
        });
        let output_panel = cx.new(|cx| OutputPanel::new(shared.clone(), window, cx));
        let (dock_area, dock_skin) =
            AlchitryDockRenderer::dock_area("alchitry-editors", Some(1), window, cx);
        dock_skin.set_panel_style(PanelStyle::TabBar, cx);
        dock_skin.set_close_button_visible(false, cx);
        dock_area.update(cx, |area, cx| {
            area.set_center(
                DockLayout::tabs().panel_view(panel_handle(empty_editor_panel.clone()), cx),
                window,
                cx,
            );
        });
        let (output_dock_area, output_dock_skin) =
            AlchitryDockRenderer::dock_area("alchitry-output", Some(1), window, cx);
        output_dock_skin.set_panel_style(PanelStyle::TabBar, cx);
        let output_tabs = DockLayout::tabs()
            .panel_view(panel_handle(output_panel.clone()), cx)
            .panel_view(panel_handle(summary_panel.clone()), cx);
        output_dock_area.update(cx, |area, cx| {
            area.set_locked(true, window, cx);
            area.set_center(output_tabs, window, cx);
        });
        let horizontal_resizable = cx.new(|_| ResizableState::default());
        let vertical_resizable = cx.new(|_| ResizableState::default());
        let dock_subscription =
            cx.subscribe_in(&dock_area, window, |_, _, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.reconcile_dock_layout(window, cx);
                        });
                    });
                }
            });

        #[cfg_attr(test, allow(unused_mut))]
        let mut shell = Self {
            dock_area,
            _dock_skin: dock_skin,
            output_dock_area,
            _output_dock_skin: output_dock_skin,
            horizontal_resizable,
            vertical_resizable,
            project_panel,
            empty_editor_panel,
            editor_panels: Vec::new(),
            summary_panel,
            output_panel,
            shared,
            templates,
            selected_template: 0,
            selected_board: 0,
            name_input: cx.new(|cx| InputState::new(window, cx).placeholder("Project name")),
            new_file_name_input: cx.new(|cx| InputState::new(window, cx).placeholder("File name")),
            destination_parent: None,
            show_create_project: false,
            new_file_kind: None,
            new_file_error: None,
            rename_target_file: None,
            rename_input: cx.new(|cx| InputState::new(window, cx).placeholder("New file name")),
            rename_error: None,
            show_settings: false,
            settings_error: None,
            settings_store: {
                #[cfg(test)]
                {
                    SettingsStore::in_memory(Default::default())
                }
                #[cfg(not(test))]
                {
                    SettingsStore::load_default()
                }
            },
            vivado_path_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Auto-detect or PATH (e.g. /opt/Xilinx/2025.2/Vivado)")
            }),
            icecube_path_input: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Auto-detect (e.g. /opt/lattice/iCEcube2.2020.12)")
            }),
            icecube_license_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Path to license.dat (or LM_LICENSE_FILE)")
            }),
            tclsh_path_input: cx
                .new(|cx| InputState::new(window, cx).placeholder("tclsh (default from PATH)")),
            template_error,
            _dock_subscription: dock_subscription,
            active_job: None,
            pending_dialog: None,
            next_dialog_id: 0,
            project_revision: 0,
        };
        #[cfg(not(test))]
        if let Some(last_project) = shell.settings_store.settings().last_project.clone() {
            shell.open_project_path(last_project, window, cx);
        }
        shell
    }

    pub(super) fn notify_panels(&self, cx: &mut Context<Self>) {
        self.project_panel.update(cx, |_, cx| cx.notify());
        for entry in &self.editor_panels {
            entry.panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        self.empty_editor_panel.update(cx, |_, cx| cx.notify());
        self.summary_panel.update(cx, |_, cx| cx.notify());
        self.output_panel.update(cx, |_, cx| cx.notify());
    }

    pub(crate) fn prune_closed_editor_panels(&mut self, cx: &App) {
        let area = self.dock_area.read(cx);
        self.editor_panels
            .retain(|entry| area.panel(PanelId::from(entry.panel.entity_id())).is_some());
    }

    fn reconcile_dock_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);
        let active_valid = (*self.shared.active_file.borrow()).is_some_and(|active| {
            self.editor_panels
                .iter()
                .any(|entry| entry.panel.read(cx).file == active)
        });
        if !active_valid {
            *self.shared.active_file.borrow_mut() = self
                .editor_panels
                .last()
                .map(|entry| entry.panel.read(cx).file);
        }
        if self.editor_panels.is_empty() {
            self.ensure_editor_placeholder(window, cx);
        }
        cx.notify();
    }

    fn ensure_editor_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let empty_id = PanelId::from(self.empty_editor_panel.entity_id());
        if self.dock_area.read(cx).panel(empty_id).is_some() {
            return;
        }
        let empty_panel = self.empty_editor_panel.clone();
        self.dock_area.update(cx, |area, cx| {
            area.set_center(
                DockLayout::tabs().panel_view(panel_handle(empty_panel), cx),
                window,
                cx,
            );
        });
    }

    pub(crate) fn close_editor_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .editor_panels
            .iter()
            .find(|entry| entry.panel.entity_id() == panel_id)
            .map(|entry| entry.panel.clone())
        else {
            return;
        };
        self.dock_area.update(cx, |area, cx| {
            area.remove_panel(panel, window, cx);
        });
        self.reconcile_dock_layout(window, cx);
    }

    pub(crate) fn reset_editor_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panels = self
            .editor_panels
            .drain(..)
            .map(|entry| entry.panel)
            .collect::<Vec<_>>();
        self.dock_area.update(cx, |area, cx| {
            for panel in panels {
                area.remove_panel(panel, window, cx);
            }
        });
        self.ensure_editor_placeholder(window, cx);
    }

    fn active_editor_panel(&mut self, window: &Window, cx: &App) -> Option<Entity<EditorTabPanel>> {
        self.prune_closed_editor_panels(cx);
        if let Some(focused) = self.editor_panels.iter().find(|entry| {
            entry
                .panel
                .read(cx)
                .editor
                .focus_handle(cx)
                .contains_focused(window, cx)
        }) {
            return Some(focused.panel.clone());
        }
        if let Some(active) = *self.shared.active_file.borrow()
            && let Some(entry) = self
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == active)
        {
            return Some(entry.panel.clone());
        }
        self.editor_panels.last().map(|entry| entry.panel.clone())
    }

    fn find_editor_target_group(&self, window: &Window, cx: &App) -> Option<NodeId> {
        let area = self.dock_area.read(cx);
        let tree = area.layout(DockPlacement::Center)?;
        if let Some(focused) = self.editor_panels.iter().find(|entry| {
            entry
                .panel
                .read(cx)
                .editor
                .focus_handle(cx)
                .contains_focused(window, cx)
        }) && let Some(node) = tree.find_panel_node(PanelId::from(focused.panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(active) = *self.shared.active_file.borrow()
            && let Some(entry) = self
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == active)
            && let Some(node) = tree.find_panel_node(PanelId::from(entry.panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(entry) = self.editor_panels.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(entry.panel.entity_id()))
        {
            return Some(node);
        }
        tree.find_panel_node(PanelId::from(self.empty_editor_panel.entity_id()))
    }

    pub(crate) fn open_file(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorTabPanel>> {
        self.prune_closed_editor_panels(cx);
        *self.shared.active_file.borrow_mut() = Some(file);
        if let Some(existing) = self
            .editor_panels
            .iter()
            .find(|entry| {
                entry.panel.read(cx).file == file
                    && entry
                        .panel
                        .read(cx)
                        .editor
                        .focus_handle(cx)
                        .contains_focused(window, cx)
            })
            .or_else(|| {
                self.editor_panels
                    .iter()
                    .find(|entry| entry.panel.read(cx).file == file)
            })
            .map(|entry| entry.panel.clone())
        {
            let panel_id = PanelId::from(existing.entity_id());
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(panel_id, window, cx);
            });
            existing.read(cx).editor.focus_handle(cx).focus(window, cx);
            cx.notify();
            return Some(existing);
        }

        let panel = EditorTabPanel::create(
            self.shared.clone(),
            file,
            cx.entity().downgrade(),
            window,
            cx,
        )?;
        let subscription = cx.subscribe_in(
            &panel,
            window,
            |this, _, event: &DocumentChanged, window, cx| {
                this.sync_document_views(event.file, window, cx);
                this.notify_panels(cx);
            },
        );
        let target_group = self.find_editor_target_group(window, cx);
        let empty_id = PanelId::from(self.empty_editor_panel.entity_id());
        let empty_panel = self.empty_editor_panel.clone();
        let panel_id = PanelId::from(panel.entity_id());
        self.dock_area.update(cx, |area, cx| {
            if let Some(node) = target_group {
                area.add_panel_view(
                    panel_handle(panel.clone()),
                    DockPlacement::Center,
                    None,
                    window,
                    cx,
                );
                area.move_panel(
                    panel_id,
                    InsertTarget::Tabs {
                        node,
                        ix: None,
                        activate: true,
                    },
                    window,
                    cx,
                );
                if area.panel(empty_id).is_some() {
                    area.remove_panel(empty_panel, window, cx);
                }
            } else {
                area.set_center(
                    DockLayout::tabs().panel_view(panel_handle(panel.clone()), cx),
                    window,
                    cx,
                );
            }
        });
        self.editor_panels.push(EditorTabEntry {
            panel: panel.clone(),
            _subscription: subscription,
        });
        panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        cx.notify();
        Some(panel)
    }

    fn sync_document_views(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            if entry.panel.read(cx).file == file {
                entry.panel.update(cx, |panel, cx| {
                    panel.synchronize_view(window, cx);
                    panel.notify_tab_group(cx);
                });
            }
        }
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
        let Some(active_panel) = self.active_editor_panel(window, cx) else {
            return;
        };
        let file = active_panel.read(cx).file;
        let source_node = self
            .dock_area
            .read(cx)
            .layout(DockPlacement::Center)
            .and_then(|tree| tree.find_panel_node(PanelId::from(active_panel.entity_id())));
        let Some(source_node) = source_node else {
            return;
        };
        let Some(panel) = EditorTabPanel::create(
            self.shared.clone(),
            file,
            cx.entity().downgrade(),
            window,
            cx,
        ) else {
            return;
        };
        let subscription = cx.subscribe_in(
            &panel,
            window,
            |this, _, event: &DocumentChanged, window, cx| {
                this.sync_document_views(event.file, window, cx);
                this.notify_panels(cx);
            },
        );
        let placement = match orientation {
            SplitOrientation::Horizontal => Placement::Right,
            SplitOrientation::Vertical => Placement::Bottom,
        };
        let panel_id = PanelId::from(panel.entity_id());
        self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(panel.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
            area.move_panel(
                panel_id,
                InsertTarget::Split {
                    node: source_node,
                    placement,
                    size: None,
                },
                window,
                cx,
            );
        });
        self.editor_panels.push(EditorTabEntry {
            panel: panel.clone(),
            _subscription: subscription,
        });
        *self.shared.active_file.borrow_mut() = Some(file);
        panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn close_editor_split(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);
        let active_file = *self.shared.active_file.borrow();
        if let Some(active) = active_file {
            let matching = self
                .editor_panels
                .iter()
                .filter(|entry| entry.panel.read(cx).file == active)
                .map(|entry| entry.panel.clone())
                .collect::<Vec<_>>();
            if matching.len() > 1 {
                let duplicate = matching
                    .iter()
                    .rev()
                    .find(|panel| {
                        !panel
                            .read(cx)
                            .editor
                            .focus_handle(cx)
                            .contains_focused(window, cx)
                    })
                    .cloned()
                    .unwrap_or_else(|| matching.last().unwrap().clone());
                self.dock_area.update(cx, |area, cx| {
                    area.remove_panel(duplicate, window, cx);
                });
                self.reconcile_dock_layout(window, cx);
                return;
            }
        }
        let mut editor_groups = Vec::new();
        for entry in &self.editor_panels {
            if let Some(node) = self
                .dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .and_then(|tree| tree.find_panel_node(PanelId::from(entry.panel.entity_id())))
                && !editor_groups.contains(&node)
            {
                editor_groups.push(node);
            }
        }
        if editor_groups.len() > 1 {
            let target_group = editor_groups[0];
            let source_group = editor_groups[1];
            let panels_to_move = self
                .editor_panels
                .iter()
                .filter(|entry| {
                    self.dock_area
                        .read(cx)
                        .layout(DockPlacement::Center)
                        .and_then(|tree| {
                            tree.find_panel_node(PanelId::from(entry.panel.entity_id()))
                        })
                        == Some(source_group)
                })
                .map(|entry| PanelId::from(entry.panel.entity_id()))
                .collect::<Vec<_>>();
            self.dock_area.update(cx, |area, cx| {
                for panel_id in panels_to_move {
                    area.move_panel(
                        panel_id,
                        InsertTarget::Tabs {
                            node: target_group,
                            ix: None,
                            activate: false,
                        },
                        window,
                        cx,
                    );
                }
            });
            self.reconcile_dock_layout(window, cx);
        }
    }

    pub(super) fn with_unsaved_confirmation(
        &mut self,
        operation: String,
        allow_discard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        continuation: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !self.shared.documents.borrow().has_unsaved_changes() {
            continuation(self, window, cx);
            return;
        }
        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = AsyncMessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Unsaved changes")
                .set_description(format!("Save your changes before you {operation}?"))
                .set_buttons(MessageButtons::YesNoCancel)
                .show()
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                let proceed = match result {
                    MessageDialogResult::Yes => {
                        shell.save_all(cx);
                        !shell.shared.documents.borrow().has_unsaved_changes()
                    }
                    MessageDialogResult::No => allow_discard,
                    _ => false,
                };
                if proceed {
                    continuation(shell, window, cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn begin_dialog(&mut self) -> Option<(u64, u64)> {
        if self.pending_dialog.is_some() {
            return None;
        }
        self.next_dialog_id = self.next_dialog_id.wrapping_add(1);
        let id = self.next_dialog_id;
        self.pending_dialog = Some(id);
        Some((id, self.project_revision))
    }

    pub(super) fn dialog_is_current(&self, id: u64, project_revision: u64) -> bool {
        self.pending_dialog == Some(id) && self.project_revision == project_revision
    }

    pub(super) fn finish_dialog(&mut self, id: u64) {
        if self.pending_dialog == Some(id) {
            self.pending_dialog = None;
        }
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.pending_dialog = None;
        if !self.shared.documents.borrow().has_unsaved_changes() {
            return true;
        }
        self.with_unsaved_confirmation(
            "close the window".to_owned(),
            true,
            window,
            cx,
            |_, window, _| window.remove_window(),
        );
        false
    }

    pub(crate) fn set_session(
        &mut self,
        session: ProjectSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_session_with_initial(session, true, window, cx);
    }

    pub(crate) fn set_session_with_initial(
        &mut self,
        mut session: ProjectSession,
        open_initial_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_revision = self.project_revision.wrapping_add(1);
        self.pending_dialog = None;
        let documents = std::mem::take(&mut session.documents);
        let initial_diagnostics = session.analysis.diagnostics();
        let active_file = if open_initial_file {
            session.info.files.first().map(|file| file.id)
        } else {
            None
        };
        #[cfg(not(test))]
        let generation = session.analysis.generation();
        #[cfg(test)]
        let generation = 0;
        #[cfg(not(test))]
        let analysis_events = session.analysis.take_events();
        #[cfg(test)]
        drop(session.analysis.take_events());
        *self.shared.documents.borrow_mut() = documents;
        *self.shared.active_file.borrow_mut() = active_file;
        *self.shared.diagnostics.borrow_mut() = initial_diagnostics;
        self.shared.generation.set(generation);
        let project_path = session.info.path.clone();
        *self.shared.session.borrow_mut() = Some(session);
        self.reset_editor_tabs(window, cx);
        if open_initial_file {
            self.settings_store.set_last_project(Some(project_path));
            self.project_panel
                .update(cx, |panel, _| panel.reset_scroll());
        }
        if let Some(file) = active_file {
            self.open_file(file, window, cx);
        }
        #[cfg(not(test))]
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

    #[cfg_attr(test, allow(dead_code))]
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
        *self.shared.diagnostics.borrow_mut() = event.diagnostics.clone();
        self.prune_closed_editor_panels(cx);
        for entry in &self.editor_panels {
            entry.panel.update(cx, |panel, cx| {
                panel.apply_diagnostics(&event.diagnostics, cx);
            });
        }
        *self.shared.status.borrow_mut() = if let Some(error) = event.error {
            format!("Analysis failed: {error}")
        } else {
            format!("Analysis complete · {diagnostic_count} diagnostics")
        };
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn format_active_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.active_editor_panel(window, cx) else {
            *self.shared.status.borrow_mut() = "Open a file before formatting.".to_owned();
            cx.notify();
            return;
        };
        panel.update(cx, |panel, cx| panel.format_document(window, cx));
    }

    fn render_rename_file_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current_name = self
            .rename_target_file
            .and_then(|file| {
                self.shared.documents.borrow().get(file).and_then(|doc| {
                    doc.path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(str::to_owned)
                })
            })
            .unwrap_or_default();
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_8()
            .max_w(px(560.))
            .child(div().text_xl().font_semibold().child("Rename project file"))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Current file: {current_name}")),
            )
            .child(Input::new(&self.rename_input));
        if let Some(error) = &self.rename_error {
            form = form.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        form.child(
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new("submit-rename-file")
                        .primary()
                        .label("Rename")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.submit_rename_file(window, cx)),
                        ),
                )
                .child(
                    Button::new("cancel-rename-file")
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_rename_file(cx))),
                ),
        )
    }

    fn render_new_file_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(kind) = self.new_file_kind else {
            return div();
        };
        let (title, extension) = match kind {
            NewFileKind::Lucid => ("New Lucid source", ".luc"),
            NewFileKind::SystemVerilog => ("New SystemVerilog source", ".sv"),
            NewFileKind::Acf => ("New constraint file", ".acf"),
            NewFileKind::PythonTest => ("New Python testbench", ".py"),
        };
        let mut form = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_8()
            .max_w(px(560.))
            .child(div().text_xl().font_semibold().child(title))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "The file will be created in its project folder with {extension}."
                    )),
            )
            .child(Input::new(&self.new_file_name_input));
        if let Some(error) = &self.new_file_error {
            form = form.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        form.child(
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new("create-project-file")
                        .primary()
                        .label("Create")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.submit_new_file(window, cx)),
                        ),
                )
                .child(
                    Button::new("cancel-create-file")
                        .outline()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_new_file(cx))),
                ),
        )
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
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose_destination(window, cx)
                            })),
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
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_format_document))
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
                        if this.request_close(window, cx) {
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
                                            .menu("Format Document", Box::new(FormatDocument))
                                            .separator()
                                            .menu("Settings…", Box::new(OpenSettings))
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_build(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("run-simulation")
                                    .ghost()
                                    .small()
                                    .icon(Icon::default().path("alchitry/icons/simulate.svg"))
                                    .label("Run")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_simulation(window, cx)
                                    })),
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
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_editor_split(window, cx)
                                    })),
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
                            )
                            .child(
                                Button::new("open-settings")
                                    .ghost()
                                    .small()
                                    .icon(Icon::new(IconName::Settings))
                                    .label("Settings")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_settings(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(if self.rename_target_file.is_some() {
                div()
                    .id("workspace-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(self.render_rename_file_form(cx))
                    .into_any_element()
            } else if self.new_file_kind.is_some() {
                div()
                    .id("workspace-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(self.render_new_file_form(cx))
                    .into_any_element()
            } else if self.show_create_project {
                div()
                    .id("workspace-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(self.render_create_form(cx))
                    .into_any_element()
            } else if self.show_settings {
                div()
                    .id("workspace-form-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(self.render_settings_form(cx))
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        v_resizable("workspace-vertical")
                            .with_state(&self.vertical_resizable)
                            .child(
                                resizable_panel().child(
                                    h_resizable("workspace-horizontal")
                                        .with_state(&self.horizontal_resizable)
                                        .child(
                                            resizable_panel()
                                                .size(px(260.))
                                                .fixed()
                                                .child(self.project_panel.clone()),
                                        )
                                        .child(resizable_panel().child(self.dock_area.clone())),
                                ),
                            )
                            .child(
                                resizable_panel()
                                    .size(px(220.))
                                    .fixed()
                                    .child(self.output_dock_area.clone()),
                            ),
                    )
                    .into_any_element()
            })
            .child(
                div()
                    .id("workspace-status-bar")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(26.))
                    .px_3()
                    .bg(cx.theme().status_bar)
                    .text_xs()
                    .test_support()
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

    fn on_build_project(&mut self, _: &BuildProject, window: &mut Window, cx: &mut Context<Self>) {
        self.start_build(window, cx);
    }

    fn on_run_simulation(
        &mut self,
        _: &RunSimulation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_simulation(window, cx);
    }

    fn on_cancel_job(&mut self, _: &CancelJob, _: &mut Window, cx: &mut Context<Self>) {
        self.cancel_job(cx);
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(window, cx);
    }

    fn on_format_document(
        &mut self,
        _: &FormatDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format_active_editor(window, cx);
    }
}

pub(crate) fn register_keybindings(cx: &mut App) {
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
    let settings_shortcut = if cx.platform_info().is_mac() {
        KeyBinding::new("cmd-,", OpenSettings, Some(WORKSPACE_CONTEXT))
    } else {
        KeyBinding::new("ctrl-,", OpenSettings, Some(WORKSPACE_CONTEXT))
    };
    let mut bindings = vec![
        open_shortcut,
        new_shortcut,
        save_shortcut,
        save_copy_shortcut,
        settings_shortcut,
    ];
    if cx.platform_info().is_mac() {
        bindings.push(KeyBinding::new(
            "cmd-shift-f",
            FormatDocument,
            Some(WORKSPACE_CONTEXT),
        ));
        bindings.push(KeyBinding::new(
            "cmd-shift-f",
            FormatDocument,
            Some("Input"),
        ));
    } else {
        bindings.push(KeyBinding::new(
            "ctrl-shift-f",
            FormatDocument,
            Some(WORKSPACE_CONTEXT),
        ));
    }
    cx.bind_keys(bindings);
}

pub(crate) fn run() {
    application()
        .with_assets(language::theme::LabsAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            language::theme::LabsTheme::dark().apply(cx);
            register_keybindings(cx);
            cx.set_menus(vec![Menu::new("File").items([
                MenuItem::action("Open Project…", OpenProject),
                MenuItem::action("New Project…", NewProject),
                MenuItem::action("Save", SaveFiles),
                MenuItem::action("Save Project Copy…", SaveProjectCopy),
                MenuItem::action("New Lucid File…", NewLucidFile),
                MenuItem::action("New SystemVerilog File…", NewSystemVerilogFile),
                MenuItem::action("New ACF Constraint…", NewAcfFile),
                MenuItem::action("New Python Testbench…", NewPythonTestbench),
                MenuItem::action("Format Document", FormatDocument),
                MenuItem::action("Build Project", BuildProject),
                MenuItem::action("Run Simulation", RunSimulation),
                MenuItem::action("Cancel Job", CancelJob),
                MenuItem::action("Settings…", OpenSettings),
            ])]);
            open_window(TitleBar::window_options(), cx, |window, cx| {
                let shell = cx.new(|cx| WorkspaceShell::new(window, cx));
                let weak_shell = shell.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    weak_shell
                        .update(cx, |shell, cx| shell.request_close(window, cx))
                        .unwrap_or(true)
                });
                shell
            })
            .detach_and_log_err(cx);
        });
}
