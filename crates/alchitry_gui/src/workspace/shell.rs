use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use super::{
    BuildState, DocumentChanged, DocumentFocusLost, EditorTabPanel, EmptyEditorPanel, OutputPanel,
    ProjectPanel, ProjectSummaryPanel, SerialTerminalPanel, SharedWorkspace,
    shortcuts::apply_keybindings,
};
use crate::{
    document::DocumentStore,
    jobs::JobControl,
    language,
    project::ProjectSession,
    settings::{
        EditorLayout, LineWrapTarget, SavedPane, SavedPaneAxis, SavedPaneChild, SavedTab,
        SavedWindowBounds, SavedWindowMode, SettingsStore, ThemeMode,
    },
    ui::{
        AlchitryDockRenderer, ConfirmationPrompt, FrameRateMonitor, FrameRateSample,
        SmoothScrollHandle, TabHoverHandler, modal_backdrop, sash_handle_appearance,
    },
};
use alchitry_build::read_build_reports;
use alchitry_diagnostics::FileId;
use alchitry_library::{Template, list_templates};
use gpui_kit::{
    base::{Placement, dock::PanelInfo},
    component::{
        ActiveTheme, ResizablePanelEvent, TitleBar,
        dock::{
            DockArea, DockEvent, DockLayout, DockPlacement, DockSkin, InsertTarget, NodeId,
            PaneRef, PanelHandle, PanelId, PanelState, PanelStyle, panel_handle,
        },
        input::InputState,
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    },
    prelude::FluentBuilder,
    *,
};

/// A dull red that flags the frame time indicator when a frame was dropped.
const DROPPED_FRAME_COLOR: Hsla = hsla(0.0, 0.45, 0.45, 1.0);
const AUTOSAVE_DELAY: Duration = Duration::from_secs(1);
const RELOAD_FROM_DISK: &str = "Reload from Disk";
const KEEP_EDITOR_CHANGES: &str = "Keep Editor Changes";

pub(crate) struct EditorTabEntry {
    pub(crate) panel: Entity<EditorTabPanel>,
    _document_changed_subscription: Subscription,
    _document_focus_lost_subscription: Subscription,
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
    pub(crate) serial_terminals: Vec<Entity<SerialTerminalPanel>>,
    pub(crate) summary_panel: Entity<ProjectSummaryPanel>,
    pub(crate) output_panel: Entity<OutputPanel>,
    pub(crate) shared: SharedWorkspace,
    pub(crate) templates: Vec<Template>,
    pub(crate) rename_target_file: Option<FileId>,
    pub(crate) rename_input: Entity<InputState>,
    pub(crate) rename_scroll: SmoothScrollHandle,
    pub(crate) rename_error: Option<String>,
    pub(crate) settings_store: SettingsStore,
    pub(crate) dialog_window: Option<AnyWindowHandle>,
    pub(crate) dialog_window_pending: bool,
    pub(crate) template_error: Option<String>,
    pub(crate) _dock_subscription: Subscription,
    _horizontal_resize_subscription: Subscription,
    _vertical_resize_subscription: Subscription,
    _keystroke_interceptor: Subscription,
    pub(crate) active_job: Option<JobControl>,
    pub(crate) active_job_is_build: bool,
    pub(crate) refresh_project_after_job: bool,
    pub(crate) external_tool_running: bool,
    pub(crate) pending_dialog: Option<u64>,
    pub(crate) next_dialog_id: u64,
    pub(crate) project_revision: u64,
    autosave_task: Option<Task<()>>,
    _activation_subscription: Subscription,
    frame_rate: FrameRateMonitor,
    displayed_fps: FrameRateSample,
    project_panel_cache_key: Option<(Option<FileId>, u64, u64, usize)>,
}

impl WorkspaceShell {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (templates, template_error) = match list_templates() {
            Ok(templates) => (templates, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let settings_store = {
            #[cfg(test)]
            {
                SettingsStore::in_memory(Default::default())
            }
            #[cfg(not(test))]
            {
                SettingsStore::load_default()
            }
        };
        match settings_store.settings().theme {
            ThemeMode::Dark => language::theme::LabsTheme::dark().apply(cx),
            ThemeMode::Light => language::theme::LabsTheme::light().apply(cx),
        }
        apply_keybindings(&settings_store.settings().shortcuts, cx);
        let shared = SharedWorkspace {
            session: Rc::new(RefCell::new(None)),
            documents: Rc::new(RefCell::new(DocumentStore::default())),
            active_file: Rc::new(RefCell::new(None)),
            generation: Rc::new(Cell::new(0)),
            diagnostics: Rc::new(RefCell::new(Vec::new())),
            status: Rc::new(RefCell::new("Ready".to_owned())),
            job_output: Rc::new(RefCell::new(Vec::new())),
            last_build: Rc::new(RefCell::new(None)),
            editor_line_wrap: Rc::new(Cell::new(settings_store.line_wrap(LineWrapTarget::Editor))),
            build_log_line_wrap: Rc::new(Cell::new(
                settings_store.line_wrap(LineWrapTarget::BuildLog),
            )),
            editor_scrollbar: Rc::new(Cell::new(
                settings_store.scrollbar_style(LineWrapTarget::Editor),
            )),
            build_log_scrollbar: Rc::new(Cell::new(
                settings_store.scrollbar_style(LineWrapTarget::BuildLog),
            )),
        };
        let shell_weak = cx.entity().downgrade();
        let shell_for_keystrokes = shell_weak.clone();
        let main_window_handle = window.window_handle();
        let keystroke_interceptor = cx.intercept_keystrokes(move |_, event_window, cx| {
            if event_window.window_handle().window_id() != main_window_handle.window_id() {
                return;
            }
            let (blocked, dialog_window) = shell_for_keystrokes
                .update(cx, |shell, _| {
                    (shell.dialog_modal_blocked(), shell.dialog_window)
                })
                .unwrap_or_default();
            if blocked {
                cx.stop_propagation();
                if let Some(dialog_window) = dialog_window {
                    let _ = dialog_window.update(cx, |_, window, _| window.activate_window());
                }
            }
        });
        let project_panel =
            cx.new(|cx| ProjectPanel::new(cx.focus_handle(), shared.clone(), shell_weak.clone()));
        let empty_editor_panel = cx.new(|cx| EmptyEditorPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
        });
        let output_panel = cx.new(|cx| OutputPanel::new(shared.clone(), window, cx));
        let summary_panel = cx.new(|cx| ProjectSummaryPanel {
            focus_handle: cx.focus_handle(),
            shared: shared.clone(),
            shell: shell_weak,
            scroll: SmoothScrollHandle::default(),
        });
        let tab_hover_handler: TabHoverHandler = Rc::new(|panel, is_hovered, window, cx| {
            let changed = if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<EditorTabPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<SerialTerminalPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else {
                return;
            };
            if changed {
                window.refresh();
            }
        });
        let (dock_area, dock_skin) = AlchitryDockRenderer::dock_area_with_tab_hover(
            "alchitry-editors",
            Some(1),
            Some(tab_hover_handler),
            window,
            cx,
        );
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
            .panel_view(panel_handle(summary_panel.clone()), cx)
            .panel_view(panel_handle(output_panel.clone()), cx);
        output_dock_area.update(cx, |area, cx| {
            area.set_locked(true, window, cx);
            area.set_center(output_tabs, window, cx);
        });
        let horizontal_resizable = cx.new(|_| ResizableState::default());
        let vertical_resizable = cx.new(|_| ResizableState::default());
        let horizontal_resize_subscription = cx.subscribe_in(
            &horizontal_resizable,
            window,
            |_, _, event: &ResizablePanelEvent, window, cx| {
                if matches!(event, ResizablePanelEvent::Resized) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.save_panel_sizes(cx));
                    });
                }
            },
        );
        let vertical_resize_subscription = cx.subscribe_in(
            &vertical_resizable,
            window,
            |_, _, event: &ResizablePanelEvent, window, cx| {
                if matches!(event, ResizablePanelEvent::Resized) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.save_panel_sizes(cx));
                    });
                }
            },
        );
        let dock_subscription =
            cx.subscribe_in(&dock_area, window, |_, _, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.reconcile_dock_layout(window, cx);
                            shell.save_editor_layout(cx);
                        });
                    });
                }
            });
        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            shell.observe_window_activation(window, cx);
        });

        let frame_rate = FrameRateMonitor::new(window, cx);
        let displayed_fps = frame_rate.current();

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
            serial_terminals: Vec::new(),
            summary_panel,
            output_panel,
            shared,
            templates,
            rename_target_file: None,
            rename_input: cx.new(|cx| InputState::new(window, cx).placeholder("New file name")),
            rename_scroll: SmoothScrollHandle::default(),
            rename_error: None,
            settings_store,
            dialog_window: None,
            dialog_window_pending: false,
            template_error,
            _dock_subscription: dock_subscription,
            _keystroke_interceptor: keystroke_interceptor,
            active_job: None,
            active_job_is_build: false,
            refresh_project_after_job: false,
            external_tool_running: false,
            pending_dialog: None,
            next_dialog_id: 0,
            project_revision: 0,
            autosave_task: None,
            _activation_subscription: activation_subscription,
            frame_rate,
            displayed_fps,
            project_panel_cache_key: None,
            _horizontal_resize_subscription: horizontal_resize_subscription,
            _vertical_resize_subscription: vertical_resize_subscription,
        };
        let weak_shell = cx.entity().downgrade();
        let fps_window = window.window_handle();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let updated = fps_window.update(cx, |_, window, cx| {
                    weak_shell.update(cx, |shell, cx| {
                        let sample = shell.frame_rate.sample(window, cx);
                        if sample != shell.displayed_fps {
                            shell.displayed_fps = sample;
                            cx.notify();
                        }
                    })
                });
                if !matches!(updated, Ok(Ok(()))) {
                    break;
                }
            }
        })
        .detach();
        #[cfg(not(test))]
        {
            let weak_shell = cx.entity().downgrade();
            let window_handle = window.window_handle();
            cx.spawn(async move |_, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let updated = window_handle.update(cx, |_, window, cx| {
                        weak_shell.update(cx, |shell, cx| {
                            shell.check_external_changes(window, cx);
                        })
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        #[cfg(not(test))]
        if let Some(last_project) = shell.settings_store.settings().last_project.clone() {
            shell.open_project_path(last_project, window, cx);
        }
        shell
    }

    fn dialog_modal_blocked(&self) -> bool {
        self.dialog_window.is_some() || self.dialog_window_pending || self.external_tool_running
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
        for panel in &self.serial_terminals {
            panel.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn prune_closed_editor_panels(&mut self, cx: &App) {
        let area = self.dock_area.read(cx);
        self.editor_panels
            .retain(|entry| area.panel(PanelId::from(entry.panel.entity_id())).is_some());
        self.serial_terminals
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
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
        if self.editor_panels.is_empty() && self.serial_terminals.is_empty() {
            self.ensure_editor_placeholder(window, cx);
        }
        cx.notify();
    }

    fn ensure_editor_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editor_panels.is_empty() || !self.serial_terminals.is_empty() {
            return;
        }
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

    pub(crate) fn capture_editor_layout(&self, cx: &App) -> Option<EditorLayout> {
        let center = capture_saved_pane(&self.dock_area.read(cx).dump(cx).center)?;
        let active_file = self.shared.active_file.borrow().and_then(|file| {
            self.shared
                .documents
                .borrow()
                .get(file)
                .map(|document| document.path.clone())
        });
        Some(EditorLayout {
            center,
            active_file,
        })
    }

    fn save_editor_layout(&mut self, cx: &App) {
        let project_path = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone());
        if let Some(project_path) = project_path {
            let layout = self.capture_editor_layout(cx);
            self.settings_store.set_editor_layout(project_path, layout);
        }
    }

    fn save_panel_sizes(&mut self, cx: &App) {
        let mut layout = self.settings_store.settings().layout.clone();
        if let Some(width) = self.horizontal_resizable.read(cx).sizes().first() {
            layout.project_panel_width = Some(f32::from(*width));
        }
        if let Some(height) = self.vertical_resizable.read(cx).sizes().get(1) {
            layout.output_panel_height = Some(f32::from(*height));
        }
        self.settings_store.set_workspace_layout(layout);
    }

    fn save_workspace_state(&mut self, window: &Window, cx: &App) {
        let mut layout = self.settings_store.settings().layout.clone();
        layout.window = Some(saved_window_bounds(window.window_bounds()));
        if let Some(width) = self.horizontal_resizable.read(cx).sizes().first() {
            layout.project_panel_width = Some(f32::from(*width));
        }
        if let Some(height) = self.vertical_resizable.read(cx).sizes().get(1) {
            layout.output_panel_height = Some(f32::from(*height));
        }
        self.settings_store.set_workspace_layout(layout);
        self.save_editor_layout(cx);
    }

    fn restore_saved_pane(
        &mut self,
        saved: &SavedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<DockLayout> {
        match saved {
            SavedPane::Split { axis, children } => {
                let mut restored = Vec::new();
                for child in children {
                    if let Some(pane) = self.restore_saved_pane(&child.pane, window, cx) {
                        let size = child
                            .size
                            .filter(|size| size.is_finite() && *size > 0.0)
                            .map(px);
                        restored.push((pane, size));
                    }
                }
                if restored.is_empty() {
                    return None;
                }
                if restored.len() == 1 {
                    return restored.pop().map(|(pane, _)| pane);
                }
                let mut split = match axis {
                    SavedPaneAxis::Horizontal => DockLayout::h_split(),
                    SavedPaneAxis::Vertical => DockLayout::v_split(),
                };
                for (pane, size) in restored {
                    split = split.child(pane, size);
                }
                Some(split)
            }
            SavedPane::Tabs { tabs, active } => {
                let mut panels = Vec::new();
                let mut restored_active = None;
                for (index, tab) in tabs.iter().enumerate() {
                    let panel = match tab {
                        SavedTab::File { path } => {
                            let file = self
                                .shared
                                .documents
                                .borrow()
                                .iter()
                                .find(|document| document.path.as_path() == path.as_path())
                                .map(|document| document.id);
                            file.and_then(|file| self.create_editor_panel(file, window, cx))
                                .map(|panel| panel_handle(panel))
                        }
                        SavedTab::SerialTerminal => {
                            let shell = cx.entity().downgrade();
                            let panel = cx.new(|cx| SerialTerminalPanel::new(shell, window, cx));
                            self.serial_terminals.push(panel.clone());
                            Some(panel_handle(panel))
                        }
                    };
                    if let Some(panel) = panel {
                        if index == *active {
                            restored_active = Some(panels.len());
                        }
                        panels.push(panel);
                    }
                }
                if panels.is_empty() {
                    return None;
                }
                let active = restored_active.unwrap_or_else(|| (*active).min(panels.len() - 1));
                let mut group = DockLayout::tabs();
                for panel in panels {
                    group = group.panel_view(panel, cx);
                }
                Some(group.active_index(active))
            }
        }
    }

    pub(crate) fn restore_editor_layout(
        &mut self,
        layout: &EditorLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(center) = self.restore_saved_pane(&layout.center, window, cx) else {
            self.reset_editor_tabs(window, cx);
            return false;
        };
        let empty_panel = self.empty_editor_panel.clone();
        self.dock_area.update(cx, |area, cx| {
            area.set_center(center, window, cx);
            let empty_id = PanelId::from(empty_panel.entity_id());
            if area.panel(empty_id).is_some() {
                area.remove_panel(empty_panel, window, cx);
            }
        });
        self.prune_closed_editor_panels(cx);

        let active = layout
            .active_file
            .as_deref()
            .and_then(|path| {
                self.shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|document| document.path.as_path() == path)
                    .map(|document| document.id)
            })
            .filter(|file| {
                self.editor_panels
                    .iter()
                    .any(|entry| entry.panel.read(cx).file == *file)
            })
            .or_else(|| {
                self.editor_panels
                    .first()
                    .map(|entry| entry.panel.read(cx).file)
            });
        *self.shared.active_file.borrow_mut() = active;
        if let Some(file) = active
            && let Some(panel) = self
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == file)
                .map(|entry| entry.panel.clone())
        {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        } else if let Some(panel) = self.serial_terminals.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
        true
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

    pub(crate) fn close_serial_terminal(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .serial_terminals
            .iter()
            .find(|panel| panel.entity_id() == panel_id)
            .cloned()
        else {
            return;
        };
        self.dock_area.update(cx, |area, cx| {
            area.remove_panel(panel, window, cx);
        });
        self.reconcile_dock_layout(window, cx);
    }

    pub(crate) fn switch_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);
        let target_group = {
            let area = self.dock_area.read(cx);
            let Some(tree) = area.layout(DockPlacement::Center) else {
                return;
            };
            self.editor_panels
                .iter()
                .find(|entry| {
                    entry
                        .panel
                        .read(cx)
                        .editor
                        .focus_handle(cx)
                        .contains_focused(window, cx)
                })
                .and_then(|entry| tree.find_panel_node(PanelId::from(entry.panel.entity_id())))
                .or_else(|| {
                    self.serial_terminals
                        .iter()
                        .find(|panel| panel.read(cx).focus_handle(cx).contains_focused(window, cx))
                        .and_then(|panel| tree.find_panel_node(PanelId::from(panel.entity_id())))
                })
                .or_else(|| self.find_editor_target_group(window, cx))
        };
        let Some(node_id) = target_group else {
            return;
        };
        let next_panel = {
            let area = self.dock_area.read(cx);
            let Some(tree) = area.layout(DockPlacement::Center) else {
                return;
            };
            let Some(node) = tree.find_node(node_id) else {
                return;
            };
            let PaneRef::Tabs { panels, active_ix } = node.kind() else {
                return;
            };
            if panels.len() <= 1 {
                return;
            }
            let next_ix = (active_ix as isize + delta).rem_euclid(panels.len() as isize) as usize;
            panels[next_ix]
        };
        self.dock_area.update(cx, |area, cx| {
            area.select_panel(next_panel, window, cx);
        });
        if let Some(entry) = self
            .editor_panels
            .iter()
            .find(|entry| PanelId::from(entry.panel.entity_id()) == next_panel)
        {
            *self.shared.active_file.borrow_mut() = Some(entry.panel.read(cx).file);
            entry
                .panel
                .read(cx)
                .editor
                .focus_handle(cx)
                .focus(window, cx);
        } else if let Some(panel) = self
            .serial_terminals
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == next_panel)
        {
            panel.read(cx).focus_handle(cx).focus(window, cx);
        }
        self.save_editor_layout(cx);
        self.notify_panels(cx);
        cx.notify();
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
        if let Some(focused) = self
            .serial_terminals
            .iter()
            .find(|panel| panel.read(cx).focus_handle(cx).contains_focused(window, cx))
            && let Some(node) = tree.find_panel_node(PanelId::from(focused.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.serial_terminals.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        tree.find_panel_node(PanelId::from(self.empty_editor_panel.entity_id()))
    }

    fn create_editor_panel(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorTabPanel>> {
        let panel = EditorTabPanel::create(
            self.shared.clone(),
            file,
            cx.entity().downgrade(),
            window,
            cx,
        )?;
        let document_changed_subscription = cx.subscribe_in(
            &panel,
            window,
            |this, _, event: &DocumentChanged, window, cx| {
                this.schedule_autosave(window, cx);
                this.sync_document_views(event.file, window, cx);
                this.notify_panels(cx);
            },
        );
        let document_focus_lost_subscription = cx.subscribe_in(
            &panel,
            window,
            |this, _, event: &DocumentFocusLost, window, cx| {
                this.focus_lost(event.file, window, cx);
            },
        );
        self.editor_panels.push(EditorTabEntry {
            panel: panel.clone(),
            _document_changed_subscription: document_changed_subscription,
            _document_focus_lost_subscription: document_focus_lost_subscription,
        });
        Some(panel)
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

        let target_group = self.find_editor_target_group(window, cx);
        let panel = self.create_editor_panel(file, window, cx)?;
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
        panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        cx.notify();
        Some(panel)
    }

    pub(crate) fn open_serial_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);
        if let Some(panel) = self.serial_terminals.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }

        let shell = cx.entity().downgrade();
        let panel = cx.new(|cx| SerialTerminalPanel::new(shell, window, cx));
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
        self.serial_terminals.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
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

    pub(super) fn save_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_all_documents(cx);
        self.check_external_changes(window, cx);
    }

    pub(super) fn save_all_documents(&mut self, cx: &mut Context<Self>) {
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

    fn schedule_autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.autosave_task.take();
        self.autosave_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(AUTOSAVE_DELAY).await;
            let _ = this.update_in(cx, |shell, window, cx| shell.autosave(window, cx));
        }));
    }

    fn autosave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.shared.documents.borrow_mut().save_all() {
            *self.shared.status.borrow_mut() = format!("Could not save files: {error}");
        }
        self.notify_panels(cx);
        cx.notify();
        self.check_external_changes(window, cx);
    }

    fn focus_lost(&mut self, file: FileId, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.shared.documents.borrow_mut().save(file) {
            *self.shared.status.borrow_mut() = format!("Could not save file: {error}");
        }
        self.notify_panels(cx);
        cx.notify();
        self.check_external_changes(window, cx);
    }

    fn observe_window_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_window_active() {
            self.check_external_changes(window, cx);
        } else {
            self.autosave(window, cx);
        }
    }

    pub(crate) fn check_external_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active()
            || self.pending_dialog.is_some()
            || self.dialog_modal_blocked()
        {
            return;
        }
        let (ids, paths) = {
            let documents = self.shared.documents.borrow();
            let ids = documents.external_changes();
            let paths = ids
                .iter()
                .filter_map(|id| documents.get(*id).map(|document| document.path.clone()))
                .collect::<Vec<_>>();
            (ids, paths)
        };
        if ids.is_empty() {
            return;
        }
        let project_revision = self.project_revision;
        let message = format!(
            "The following files changed outside the editor:\n\n{}\n\nReload from disk or keep your editor changes?",
            paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        );
        self.open_confirmation_dialog(
            "File changed on disk",
            ConfirmationPrompt::new(
                message,
                KEEP_EDITOR_CHANGES,
                RELOAD_FROM_DISK,
            ),
            window,
            cx,
            move |shell, keep_changes, window, cx| {
                if shell.project_revision == project_revision {
                    shell.resolve_external_changes(&ids, !keep_changes, window, cx);
                }
            },
        );
    }

    pub(crate) fn resolve_external_changes(
        &mut self,
        ids: &[FileId],
        reload: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut resolved = 0;
        for id in ids {
            let result = if reload {
                self.shared.documents.borrow_mut().reload_from_disk(*id)
            } else {
                self.shared
                    .documents
                    .borrow_mut()
                    .overwrite_disk(*id)
                    .map(|()| true)
            };
            match result {
                Ok(true) => {
                    resolved += 1;
                    if reload {
                        if let Some(document) = self.shared.documents.borrow().get(*id).cloned()
                            && let Some(session) = self.shared.session.borrow_mut().as_mut()
                        {
                            let _ = session.analysis.update_document(
                                document.id,
                                document.path.clone(),
                                document.text,
                                document.role,
                                document.revision,
                            );
                        }
                        self.sync_document_views(*id, window, cx);
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    *self.shared.status.borrow_mut() =
                        format!("Could not resolve file change: {error}");
                }
            }
        }
        if resolved > 0 {
            if reload {
                *self.shared.status.borrow_mut() =
                    format!("Reloaded {resolved} file(s) from disk.");
            } else {
                *self.shared.status.borrow_mut() =
                    format!("Kept editor changes for {resolved} file(s).");
            }
        }
        self.notify_panels(cx);
        cx.notify();
    }

    pub(super) fn split_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let Some(panel) = self.create_editor_panel(file, window, cx) else {
            return;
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
                    placement: Placement::Right,
                    size: None,
                },
                window,
                cx,
            );
        });
        *self.shared.active_file.borrow_mut() = Some(file);
        panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.save_workspace_state(window, cx);
        self.pending_dialog = None;
        self.save_all_documents(cx);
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
        if self.shared.session.borrow().is_some() {
            self.save_workspace_state(window, cx);
        }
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
        let last_build = session.info.board.and_then(|board| {
            let project_directory = session
                .info
                .path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            let build_directory = project_directory.join("build");
            build_directory.is_dir().then(|| {
                let reports = read_build_reports(&build_directory, board, None);
                BuildState::Previous {
                    timing: reports.timing,
                    utilization: reports.utilization,
                }
            })
        });
        *self.shared.last_build.borrow_mut() = last_build;
        let project_path = session.info.path.clone();
        *self.shared.session.borrow_mut() = Some(session);
        self.reset_editor_tabs(window, cx);
        if open_initial_file {
            self.settings_store
                .set_last_project(Some(project_path.clone()));
            self.project_panel
                .update(cx, |panel, _| panel.reset_scroll());
        }
        let restored_layout = open_initial_file
            && self
                .settings_store
                .editor_layout(&project_path)
                .cloned()
                .is_some_and(|layout| self.restore_editor_layout(&layout, window, cx));
        if !restored_layout && let Some(file) = active_file {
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
}

impl Render for WorkspaceShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cache_key = (
            *self.shared.active_file.borrow(),
            self.shared.generation.get(),
            self.project_revision,
            self.shared.diagnostics.borrow().len(),
        );
        let project_panel_changed = self.project_panel_cache_key != Some(cache_key);
        self.project_panel_cache_key = Some(cache_key);
        let project_panel = if project_panel_changed {
            self.project_panel.clone().into_any_element()
        } else {
            self.project_panel
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element()
        };
        let dock_area = self
            .dock_area
            .clone()
            .cached(StyleRefinement::default().size_full());
        let output_dock_area = self
            .output_dock_area
            .clone()
            .cached(StyleRefinement::default().size_full());
        let body = self.render_active_dialog(cx).unwrap_or_else(|| {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_resizable("workspace-vertical")
                        .with_state(&self.vertical_resizable)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel().child(
                                h_resizable("workspace-horizontal")
                                    .with_state(&self.horizontal_resizable)
                                    .with_handle_appearance(sash_handle_appearance())
                                    .child(
                                        resizable_panel()
                                            .size(px(self
                                                .settings_store
                                                .settings()
                                                .layout
                                                .project_panel_width
                                                .unwrap_or(260.)))
                                            .fixed()
                                            .child(project_panel),
                                    )
                                    .child(resizable_panel().child(dock_area)),
                            ),
                        )
                        .child(
                            resizable_panel()
                                .size(px(self
                                    .settings_store
                                    .settings()
                                    .layout
                                    .output_panel_height
                                    .unwrap_or(220.)))
                                .child(output_dock_area),
                        ),
                )
                .into_any_element()
        });

        let (top, right, bottom, left) = match window.window_decorations() {
            Decorations::Client { tiling } => (
                if tiling.top { px(0.) } else { px(-1.) },
                if tiling.right { px(0.) } else { px(-1.) },
                if tiling.bottom { px(0.) } else { px(-1.) },
                if tiling.left { px(0.) } else { px(-1.) },
            ),
            _ => (px(0.), px(0.), px(0.), px(0.)),
        };
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        let dialog_modal_blocked = self.dialog_modal_blocked();
        self.bind_actions(
            div()
                .absolute()
                .top(top)
                .right(right)
                .bottom(bottom)
                .left(left)
                .flex()
                .flex_col()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right),
            cx,
        )
        .child(self.render_titlebar(cx))
        .child(body)
        .child(
            div()
                .id("workspace-status-bar")
                .flex()
                .flex_shrink_0()
                .items_center()
                .h(rems(1.625))
                .px_3()
                .border_t_1()
                .border_color(cx.theme().status_bar_border)
                .bg(cx.theme().status_bar)
                .text_xs()
                .test_support()
                // The status message (e.g. a build summary) can be long or even
                // multi-line; collapse it onto one line and clip it to the bar so
                // it can never wrap or paint out of the fixed-height status bar.
                .child(
                    div()
                        .id("status-bar-message")
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(self.shared.status.borrow().replace(['\n', '\r'], " ")),
                )
                .child({
                    let fps = self.displayed_fps.label();
                    let tooltip = self.displayed_fps.tooltip();
                    div()
                        .id("frame-rate-indicator")
                        .test_support()
                        .flex_none()
                        .text_color(if self.displayed_fps.dropped {
                            DROPPED_FRAME_COLOR
                        } else {
                            cx.theme().muted_foreground
                        })
                        .aria_label(fps.clone())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(tooltip.clone())
                                .build(window, cx)
                        })
                        .child(fps)
                }),
        )
        .when(dialog_modal_blocked, |this| {
            this.child(modal_backdrop(
                radii,
                cx,
                cx.listener(|this, _, _, cx| {
                    if let Some(dialog_window) = this.dialog_window {
                        let _ = dialog_window.update(cx, |_, window, _| window.activate_window());
                    }
                }),
            ))
        })
    }
}

fn capture_saved_pane(state: &PanelState) -> Option<SavedPane> {
    match state.panel_name.as_str() {
        "StackPanel" => {
            let axis = match state.info.axis()? {
                Axis::Horizontal => SavedPaneAxis::Horizontal,
                Axis::Vertical => SavedPaneAxis::Vertical,
            };
            let mut children = state
                .children
                .iter()
                .enumerate()
                .filter_map(|(index, child)| {
                    let pane = capture_saved_pane(child)?;
                    let size = state
                        .info
                        .sizes()
                        .and_then(|sizes| sizes.get(index))
                        .map(|size| f32::from(*size))
                        .filter(|size| size.is_finite() && *size > 0.0);
                    Some(SavedPaneChild { pane, size })
                })
                .collect::<Vec<_>>();
            match children.len() {
                0 => None,
                1 => children.pop().map(|child| child.pane),
                _ => Some(SavedPane::Split { axis, children }),
            }
        }
        "TabPanel" => {
            let active_index = state.info.active_index().unwrap_or_default();
            let tabs = state
                .children
                .iter()
                .enumerate()
                .filter_map(|(index, child)| Some((index, capture_saved_tab(child)?)))
                .collect::<Vec<_>>();
            if tabs.is_empty() {
                return None;
            }
            let active = tabs
                .iter()
                .position(|(index, _)| *index == active_index)
                .unwrap_or_else(|| active_index.min(tabs.len() - 1));
            Some(SavedPane::Tabs {
                tabs: tabs.into_iter().map(|(_, tab)| tab).collect(),
                active,
            })
        }
        _ => None,
    }
}

fn capture_saved_tab(state: &PanelState) -> Option<SavedTab> {
    match state.panel_name.as_str() {
        "EditorTabPanel" => {
            let PanelInfo::Panel(info) = &state.info else {
                return None;
            };
            let path = info.get("path")?.as_str()?;
            Some(SavedTab::File { path: path.into() })
        }
        "SerialTerminalPanel" => Some(SavedTab::SerialTerminal),
        _ => None,
    }
}

fn saved_window_bounds(bounds: WindowBounds) -> SavedWindowBounds {
    let (mode, bounds) = match bounds {
        WindowBounds::Windowed(bounds) => (SavedWindowMode::Windowed, bounds),
        WindowBounds::Maximized(bounds) => (SavedWindowMode::Maximized, bounds),
        WindowBounds::Fullscreen(bounds) => (SavedWindowMode::Fullscreen, bounds),
    };
    SavedWindowBounds {
        mode,
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    }
}

pub(crate) fn run() {
    application()
        .with_assets(language::theme::LabsAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            language::theme::LabsTheme::dark().apply(cx);
            let saved_settings = SettingsStore::load_default();
            apply_keybindings(&saved_settings.settings().shortcuts, cx);
            let mut window_options = TitleBar::window_options();
            window_options.window_min_size = Some(Size::new(px(800.), px(600.)));
            if let Some(saved) = saved_settings.settings().layout.window.clone() {
                let bounds = Bounds::new(
                    point(px(saved.x), px(saved.y)),
                    Size::new(px(saved.width), px(saved.height)),
                );
                let visible = cx.displays().iter().any(|display| {
                    let intersection = bounds.intersect(&display.bounds());
                    intersection.size.width > px(0.) && intersection.size.height > px(0.)
                });
                if saved.width >= 800. && saved.height >= 600. && visible {
                    window_options.window_bounds = Some(match saved.mode {
                        SavedWindowMode::Windowed => WindowBounds::Windowed(bounds),
                        SavedWindowMode::Maximized => WindowBounds::Maximized(bounds),
                        SavedWindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
                    });
                }
            }
            open_window(window_options, cx, |window, cx| {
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
