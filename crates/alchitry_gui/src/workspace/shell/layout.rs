use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_diagnostics::FileId;
use alchitry_library::ComponentLibrary;
use alchitry_project::{FileRole, Language};
use alchitry_sim::{Simulator, TestReport};
use gpui_kit::{
    base::{Placement, dock::PanelInfo},
    component::{
        dock::{
            DockArea, DockLayout, DockPlacement, InsertTarget, NodeId, PaneRef, PanelId,
            PanelState, panel_handle,
        },
        menu::{PopupMenu, PopupMenuItem},
    },
    *,
};

use crate::{
    panels::{
        BoardSimulationPanel, DocumentChanged, DocumentFocusLost, EditorTabPanel,
        HardwareDebuggerPanel, PinPlannerPanel, RegisterInterfacePanel, SerialTerminalPanel,
        SimulationPanel, SvPreviewPanel, TimingPanel, simulation::find_document_by_path,
    },
    services::{
        search::{ProjectSearchOptions, replace_all_in_documents},
        settings::{
            EditorLayout, SavedPane, SavedPaneAxis, SavedPaneChild, SavedTab, WorkspaceLayout,
            update_project_workspace,
        },
    },
    workspace::command_palette::PaletteMode,
};

use super::{EditorTabEntry, WorkspaceShell, saved_window_bounds};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabCloseScope {
    Single,
    Others,
    All,
    Left,
    Right,
}

fn select_tabs_to_close(panels: &[PanelId], target: PanelId, scope: TabCloseScope) -> Vec<PanelId> {
    let Some(target_ix) = panels.iter().position(|id| *id == target) else {
        return Vec::new();
    };
    match scope {
        TabCloseScope::Single => vec![target],
        TabCloseScope::Others => panels.iter().copied().filter(|id| *id != target).collect(),
        TabCloseScope::All => panels.to_vec(),
        TabCloseScope::Left => panels[..target_ix].to_vec(),
        TabCloseScope::Right => panels[target_ix + 1..].to_vec(),
    }
}

impl WorkspaceShell {
    pub(super) fn current_project_root(&self) -> Option<PathBuf> {
        self.shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.path.parent().map(Path::to_path_buf))
    }

    pub(super) fn apply_workspace_layout(
        &mut self,
        layout: WorkspaceLayout,
        cx: &mut Context<Self>,
    ) {
        self.workspace_layout = layout;
        self.horizontal_resizable.update(cx, |state, cx| {
            *state = gpui_kit::component::resizable::ResizableState::default();
            cx.notify();
        });
        self.vertical_resizable.update(cx, |state, cx| {
            *state = gpui_kit::component::resizable::ResizableState::default();
            cx.notify();
        });
    }

    pub(crate) fn prune_closed_editor_panels(&mut self, cx: &App) {
        let area = self.dock_area.read(cx);
        self.editor_panels
            .retain(|entry| area.panel(PanelId::from(entry.panel.entity_id())).is_some());
        self.serial_terminals
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.register_interfaces
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.hardware_debuggers
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.simulation_panels
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.board_simulations
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.sv_preview_panels
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.pin_planners
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.timing_panels
            .retain(|panel| area.panel(PanelId::from(panel.entity_id())).is_some());
        self.non_editor_focus_subscriptions
            .retain(|panel_id, _| area.panel(PanelId::from(*panel_id)).is_some());
        if self.timing_panels.is_empty() {
            *self.shared.timing_highlight.borrow_mut() = None;
        }
    }

    pub(super) fn reconcile_dock_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_timing_highlight = self.shared.timing_highlight.borrow().is_some();
        self.prune_closed_editor_panels(cx);
        if had_timing_highlight && self.shared.timing_highlight.borrow().is_none() {
            self.notify_panels(cx);
        }
        let active_valid = (*self.shared.active_file.borrow()).is_some_and(|active| {
            self.editor_panels
                .iter()
                .any(|entry| entry.panel.read(cx).file == active)
        });
        if !active_valid {
            let next_active = self
                .editor_panels
                .last()
                .map(|entry| entry.panel.read(cx).file);
            *self.shared.active_file.borrow_mut() = next_active;
            if let Some(file) = next_active {
                self.on_active_file_changed(file, window, cx);
            }
        }
        if self.editor_panels.is_empty()
            && self.serial_terminals.is_empty()
            && self.register_interfaces.is_empty()
            && self.hardware_debuggers.is_empty()
            && self.simulation_panels.is_empty()
            && self.board_simulations.is_empty()
            && self.sv_preview_panels.is_empty()
            && self.pin_planners.is_empty()
            && self.timing_panels.is_empty()
        {
            self.ensure_editor_placeholder(window, cx);
        }
        cx.notify();
    }

    pub(super) fn ensure_editor_placeholder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_panels.is_empty()
            || !self.serial_terminals.is_empty()
            || !self.register_interfaces.is_empty()
            || !self.hardware_debuggers.is_empty()
            || !self.simulation_panels.is_empty()
            || !self.board_simulations.is_empty()
            || !self.sv_preview_panels.is_empty()
            || !self.pin_planners.is_empty()
            || !self.timing_panels.is_empty()
        {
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

    pub(super) fn save_editor_layout(&mut self, cx: &App) {
        let Some(project_root) = self.current_project_root() else {
            return;
        };
        let layout = self.capture_editor_layout(cx);
        let _ = update_project_workspace(&project_root, |state| {
            state.editor_layout = layout;
        });
    }

    pub(super) fn save_panel_sizes(&mut self, cx: &App) {
        if let Some(width) = self
            .horizontal_resizable
            .read(cx)
            .sizes()
            .first()
            .map(|size| f32::from(*size))
            .filter(|size| size.is_finite() && *size > 0.0)
        {
            self.workspace_layout.project_panel_width = Some(width);
        }
        if let Some(height) = self
            .vertical_resizable
            .read(cx)
            .sizes()
            .get(1)
            .map(|size| f32::from(*size))
            .filter(|size| size.is_finite() && *size > 0.0)
        {
            self.workspace_layout.output_panel_height = Some(height);
        }
        if let Some(project_root) = self.current_project_root() {
            let layout = self.workspace_layout.clone();
            let _ = update_project_workspace(&project_root, |state| {
                state.layout = layout;
            });
        }
    }

    pub(super) fn save_workspace_state(&mut self, window: &Window, cx: &App) {
        self.workspace_layout.window = Some(saved_window_bounds(window.window_bounds()));
        if let Some(width) = self
            .horizontal_resizable
            .read(cx)
            .sizes()
            .first()
            .map(|size| f32::from(*size))
            .filter(|size| size.is_finite() && *size > 0.0)
        {
            self.workspace_layout.project_panel_width = Some(width);
        }
        if let Some(height) = self
            .vertical_resizable
            .read(cx)
            .sizes()
            .get(1)
            .map(|size| f32::from(*size))
            .filter(|size| size.is_finite() && *size > 0.0)
        {
            self.workspace_layout.output_panel_height = Some(height);
        }
        if let Some(project_root) = self.current_project_root() {
            let layout = self.workspace_layout.clone();
            let editor_layout = self.capture_editor_layout(cx);
            let _ = update_project_workspace(&project_root, |state| {
                state.layout = layout;
                state.editor_layout = editor_layout;
            });
        }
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
                            let focus = panel.read(cx).panel_focus_handle();
                            self.register_non_editor_panel_focus(
                                panel.entity_id(),
                                focus,
                                window,
                                cx,
                            );
                            self.serial_terminals.push(panel.clone());
                            Some(panel_handle(panel))
                        }
                        SavedTab::RegisterInterface => {
                            let shell = cx.entity().downgrade();
                            let shared = self.shared.clone();
                            let panel =
                                cx.new(|cx| RegisterInterfacePanel::new(shared, shell, window, cx));
                            let focus = panel.read(cx).focus_handle(cx);
                            self.register_non_editor_panel_focus(
                                panel.entity_id(),
                                focus,
                                window,
                                cx,
                            );
                            self.register_interfaces.push(panel.clone());
                            Some(panel_handle(panel))
                        }
                        SavedTab::HardwareDebugger => {
                            let shell = cx.entity().downgrade();
                            let shared = self.shared.clone();
                            let panel =
                                cx.new(|cx| HardwareDebuggerPanel::new(shared, shell, window, cx));
                            let focus = panel.read(cx).focus_handle(cx);
                            self.register_non_editor_panel_focus(
                                panel.entity_id(),
                                focus,
                                window,
                                cx,
                            );
                            self.hardware_debuggers.push(panel.clone());
                            Some(panel_handle(panel))
                        }
                        SavedTab::Simulation => {
                            let shell = cx.entity().downgrade();
                            let shared = self.shared.clone();
                            let panel =
                                cx.new(|cx| SimulationPanel::new(shared, shell, window, cx));
                            let focus = panel.read(cx).focus_handle(cx);
                            self.register_non_editor_panel_focus(
                                panel.entity_id(),
                                focus,
                                window,
                                cx,
                            );
                            self.simulation_panels.push(panel.clone());
                            Some(panel_handle(panel))
                        }
                        SavedTab::PinPlanner => {
                            let shell = cx.entity().downgrade();
                            let shared = self.shared.clone();
                            let panel =
                                cx.new(|cx| PinPlannerPanel::new(shared, shell, window, cx));
                            let focus = panel.read(cx).focus_handle(cx);
                            self.register_non_editor_panel_focus(
                                panel.entity_id(),
                                focus,
                                window,
                                cx,
                            );
                            self.pin_planners.push(panel.clone());
                            Some(panel_handle(panel))
                        }
                        SavedTab::TimingAnalyzer => {
                            let shell = cx.entity().downgrade();
                            let shared = self.shared.clone();
                            let panel = cx.new(|cx| TimingPanel::new(shared, shell, window, cx));
                            let focus = panel.read(cx).focus_handle(cx);
                            self.register_non_editor_panel_focus(
                                panel.entity_id(),
                                focus,
                                window,
                                cx,
                            );
                            self.timing_panels.push(panel.clone());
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
        let was_suppressing = self.suppressing_navigation_history;
        self.suppressing_navigation_history = true;
        let Some(center) = self.restore_saved_pane(&layout.center, window, cx) else {
            self.suppressing_navigation_history = was_suppressing;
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
        let mut restored_editor_panel = None;
        let mut restored_non_editor_panel = None;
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
            restored_editor_panel = Some(panel);
        } else if let Some(panel) = self.serial_terminals.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
            restored_non_editor_panel = Some(panel.entity_id());
        } else if let Some(panel) = self.register_interfaces.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
            restored_non_editor_panel = Some(panel.entity_id());
        } else if let Some(panel) = self.hardware_debuggers.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
            restored_non_editor_panel = Some(panel.entity_id());
        } else if let Some(panel) = self.simulation_panels.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
            restored_non_editor_panel = Some(panel.entity_id());
        } else if let Some(panel) = self.pin_planners.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
            restored_non_editor_panel = Some(panel.entity_id());
        } else if let Some(panel) = self.timing_panels.first() {
            panel.read(cx).focus_handle(cx).focus(window, cx);
            restored_non_editor_panel = Some(panel.entity_id());
        }
        self.suppressing_navigation_history = was_suppressing;
        if let Some(panel) = restored_editor_panel {
            self.record_editor_panel_visit(None, &panel, false, cx);
        } else if let Some(panel_id) = restored_non_editor_panel {
            self.record_non_editor_panel_visit(None, panel_id);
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
        self.request_close_editor_panel(panel_id, window, cx);
    }

    pub(super) fn finish_close_editor_panel(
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

    pub(in crate::workspace) fn finish_close_editor_panels_for_files(
        &mut self,
        files: &[FileId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panels = self
            .editor_panels
            .iter()
            .filter(|entry| files.contains(&entry.panel.read(cx).file))
            .map(|entry| entry.panel.clone())
            .collect::<Vec<_>>();
        if panels.is_empty() {
            return;
        }
        self.dock_area.update(cx, |area, cx| {
            for panel in panels {
                area.remove_panel(panel, window, cx);
            }
        });
        self.reconcile_dock_layout(window, cx);
    }

    pub(crate) fn close_deleted_file_tab(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self
            .editor_panels
            .iter()
            .find(|entry| entry.panel.entity_id() == panel_id)
            .map(|entry| entry.panel.read(cx).file)
        else {
            return;
        };
        self.finish_close_editor_panels_for_files(&[file], window, cx);
        self.remove_deleted_files_from_project(&[file], window, cx);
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

    pub(crate) fn close_register_interface(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .register_interfaces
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

    pub(crate) fn close_hardware_debugger(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .hardware_debuggers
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

    pub(crate) fn close_simulation_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .simulation_panels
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

    pub(crate) fn close_board_simulation_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .board_simulations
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

    pub(crate) fn close_pin_planner_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .pin_planners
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

    pub(crate) fn close_timing_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .timing_panels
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

    pub(crate) fn close_all_board_simulations(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panels = std::mem::take(&mut self.board_simulations);
        if panels.is_empty() {
            return;
        }
        self.dock_area.update(cx, |area, cx| {
            for panel in panels {
                area.remove_panel(panel, window, cx);
            }
        });
        self.ensure_editor_placeholder(window, cx);
    }

    fn is_closable_tab_panel(&self, panel_id: PanelId) -> bool {
        self.editor_panels
            .iter()
            .any(|entry| PanelId::from(entry.panel.entity_id()) == panel_id)
            || self
                .serial_terminals
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .register_interfaces
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .hardware_debuggers
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .simulation_panels
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .board_simulations
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .sv_preview_panels
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .pin_planners
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
            || self
                .timing_panels
                .iter()
                .any(|panel| PanelId::from(panel.entity_id()) == panel_id)
    }

    fn closable_panels_in_group(&self, node_id: NodeId, cx: &App) -> Vec<PanelId> {
        let area = self.dock_area.read(cx);
        let Some(tree) = area.layout(DockPlacement::Center) else {
            return Vec::new();
        };
        let Some(node) = tree.find_node(node_id) else {
            return Vec::new();
        };
        let PaneRef::Tabs { panels, .. } = node.kind() else {
            return Vec::new();
        };
        panels
            .iter()
            .copied()
            .filter(|id| {
                self.is_closable_tab_panel(*id)
                    && area.panel(*id).is_some_and(|panel| panel.visible(cx))
            })
            .collect()
    }

    fn remove_closable_tab_panel(
        &self,
        area: &mut DockArea,
        panel_id: PanelId,
        window: &mut Window,
        cx: &mut Context<DockArea>,
    ) {
        if let Some(panel) = self
            .editor_panels
            .iter()
            .find(|entry| PanelId::from(entry.panel.entity_id()) == panel_id)
            .map(|entry| entry.panel.clone())
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .serial_terminals
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .register_interfaces
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .hardware_debuggers
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .simulation_panels
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .board_simulations
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .sv_preview_panels
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .pin_planners
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        } else if let Some(panel) = self
            .timing_panels
            .iter()
            .find(|panel| PanelId::from(panel.entity_id()) == panel_id)
            .cloned()
        {
            area.remove_panel(panel, window, cx);
        }
    }

    pub(crate) fn close_tabs_in_group(
        &mut self,
        node_id: NodeId,
        target_panel: PanelId,
        scope: TabCloseScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prune_closed_editor_panels(cx);
        let group_panels = self.closable_panels_in_group(node_id, cx);
        let panels_to_close = select_tabs_to_close(&group_panels, target_panel, scope);
        if panels_to_close.is_empty() {
            return;
        }
        let dock_area = self.dock_area.clone();
        dock_area.update(cx, |area, cx| {
            for panel_id in panels_to_close {
                self.remove_closable_tab_panel(area, panel_id, window, cx);
            }
        });
        self.reconcile_dock_layout(window, cx);
        self.notify_panels(cx);
    }

    pub(super) fn build_tab_context_menu(
        &self,
        node_id: NodeId,
        target_panel: PanelId,
        menu: PopupMenu,
        shell: WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        let group_panels = self.closable_panels_in_group(node_id, cx);
        let Some(target_ix) = group_panels.iter().position(|id| *id == target_panel) else {
            return menu;
        };
        let has_left = target_ix > 0;
        let has_right = target_ix + 1 < group_panels.len();
        let has_others = group_panels.len() > 1;

        let item = |label: &'static str, scope: TabCloseScope, disabled: bool| {
            let shell = shell.clone();
            PopupMenuItem::new(label)
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    let shell = shell.clone();
                    // Defer closing until after PopupMenu::dismiss finishes so
                    // focus handoff runs against the restored panel rather than
                    // being overwritten by the dismissed menu.
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.close_tabs_in_group(node_id, target_panel, scope, window, cx);
                        });
                    });
                })
        };

        menu.item(item("Close", TabCloseScope::Single, false))
            .item(item("Close Other Tabs", TabCloseScope::Others, !has_others))
            .item(item("Close All Tabs", TabCloseScope::All, false))
            .separator()
            .item(item(
                "Close Tabs to the Left",
                TabCloseScope::Left,
                !has_left,
            ))
            .item(item(
                "Close Tabs to the Right",
                TabCloseScope::Right,
                !has_right,
            ))
    }

    pub(crate) fn close_sv_preview_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self
            .sv_preview_panels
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

    pub(crate) fn close_all_sv_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panels = std::mem::take(&mut self.sv_preview_panels);
        if panels.is_empty() {
            return;
        }
        self.dock_area.update(cx, |area, cx| {
            for panel in panels {
                area.remove_panel(panel, window, cx);
            }
        });
        self.ensure_editor_placeholder(window, cx);
    }

    pub(crate) fn on_active_file_changed(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sv_preview_panels.is_empty() {
            return;
        }
        self.prune_closed_editor_panels(cx);
        for panel in self.sv_preview_panels.clone() {
            panel.update(cx, |panel, cx| {
                panel.on_active_file_changed(file, window, cx);
            });
        }
    }

    pub(crate) fn notify_sv_previews_document_changed(
        &mut self,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sv_preview_panels.is_empty() {
            return;
        }
        self.prune_closed_editor_panels(cx);
        for panel in self.sv_preview_panels.clone() {
            panel.update(cx, |panel, cx| {
                panel.on_document_changed(file, window, cx);
            });
        }
    }

    fn target_lucid_file_for_preview(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> (Option<FileId>, Option<Entity<EditorTabPanel>>) {
        let active_panel = self.active_editor_panel(window, cx);
        let is_lucid = |file: FileId| {
            self.shared
                .documents
                .borrow()
                .get(file)
                .is_some_and(|doc| doc.language == Language::Lucid)
        };
        if let Some(panel) = &active_panel {
            let file = panel.read(cx).file;
            if is_lucid(file) {
                return (Some(file), Some(panel.clone()));
            }
        }
        if let Some(active) = *self.shared.active_file.borrow()
            && is_lucid(active)
        {
            return (Some(active), active_panel);
        }
        if let Some(entry) = self
            .editor_panels
            .iter()
            .find(|entry| is_lucid(entry.panel.read(cx).file))
        {
            return (Some(entry.panel.read(cx).file), Some(entry.panel.clone()));
        }
        let fallback = {
            let docs = self.shared.documents.borrow();
            docs.iter()
                .find(|doc| doc.language == Language::Lucid && doc.role == FileRole::Source)
                .or_else(|| docs.iter().find(|doc| doc.language == Language::Lucid))
                .map(|doc| doc.id)
        };
        (fallback, active_panel)
    }

    pub(crate) fn open_sv_preview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<SvPreviewPanel>> {
        self.prune_closed_editor_panels(cx);
        let (target_file, active_panel) = self.target_lucid_file_for_preview(window, cx);
        let Some(target_file) = target_file else {
            *self.shared.status.borrow_mut() =
                "Open a Lucid (.luc) file to preview generated SystemVerilog.".to_owned();
            cx.notify();
            return None;
        };

        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(existing) = self.sv_preview_panels.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(existing.entity_id()), window, cx);
            });
            existing.update(cx, |panel, cx| {
                panel.set_source_file(Some(target_file), window, cx);
            });
            existing.read(cx).focus_handle(cx).focus(window, cx);
            self.record_non_editor_panel_visit(departure, existing.entity_id());
            cx.notify();
            return Some(existing);
        }

        let shell = cx.entity().downgrade();
        let shared = self.shared.clone();
        let panel = cx.new(|cx| SvPreviewPanel::new(shared, Some(target_file), shell, window, cx));
        let focus = panel.read(cx).panel_focus_handle();
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
        let source_node = active_panel
            .as_ref()
            .and_then(|active_panel| {
                self.dock_area
                    .read(cx)
                    .layout(DockPlacement::Center)
                    .and_then(|tree| tree.find_panel_node(PanelId::from(active_panel.entity_id())))
            })
            .or_else(|| self.find_editor_target_group(window, cx));
        let empty_id = PanelId::from(self.empty_editor_panel.entity_id());
        let empty_panel = self.empty_editor_panel.clone();
        let panel_id = PanelId::from(panel.entity_id());
        let only_empty_open = self.editor_panels.is_empty()
            && self.serial_terminals.is_empty()
            && self.register_interfaces.is_empty()
            && self.hardware_debuggers.is_empty()
            && self.simulation_panels.is_empty()
            && self.board_simulations.is_empty()
            && self.sv_preview_panels.is_empty();
        self.dock_area.update(cx, |area, cx| {
            if let Some(source_node) = source_node {
                if only_empty_open && area.panel(empty_id).is_some() {
                    area.set_center(
                        DockLayout::tabs().panel_view(panel_handle(panel.clone()), cx),
                        window,
                        cx,
                    );
                } else {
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
                    if area.panel(empty_id).is_some() {
                        area.remove_panel(empty_panel, window, cx);
                    }
                }
            } else {
                area.set_center(
                    DockLayout::tabs().panel_view(panel_handle(panel.clone()), cx),
                    window,
                    cx,
                );
            }
        });
        self.sv_preview_panels.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
        Some(panel)
    }

    pub(crate) fn open_board_simulation_panel(
        &mut self,
        project_path: PathBuf,
        board: Option<Board>,
        component_library: ComponentLibrary,
        simulator: Simulator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<BoardSimulationPanel> {
        self.prune_closed_editor_panels(cx);
        if let Some(panel) = self.board_simulations.first().cloned() {
            let departure = self.snapshot_current_editor_departure(window, cx);
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.update(cx, |panel, cx| {
                panel.reload_project(project_path, board, component_library, window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return panel;
        }

        let shell = cx.entity().downgrade();
        let panel = cx.new(|cx| {
            BoardSimulationPanel::new(
                project_path,
                board,
                component_library,
                simulator,
                shell,
                window,
                cx,
            )
        });
        self.attach_board_simulation_panel(panel.clone(), window, cx);
        panel
    }

    pub(crate) fn attach_board_simulation_panel(
        &mut self,
        panel: Entity<BoardSimulationPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let departure = self.snapshot_current_editor_departure(window, cx);
        let focus = panel.read(cx).focus_handle(cx);
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.board_simulations.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
    }

    pub(crate) fn open_simulation_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SimulationPanel> {
        self.prune_closed_editor_panels(cx);
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.simulation_panels.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.update(cx, |panel, cx| panel.on_simulation_updated(cx));
            panel.read(cx).focus_handle(cx).focus(window, cx);
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return panel;
        }

        let shell = cx.entity().downgrade();
        let shared = self.shared.clone();
        let panel = cx.new(|cx| SimulationPanel::new(shared, shell, window, cx));
        let focus = panel.read(cx).focus_handle(cx);
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.simulation_panels.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
        panel
    }

    pub(crate) fn open_pin_planner(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PinPlannerPanel> {
        alchitry_analytics::track("open_pin_planner");
        self.prune_closed_editor_panels(cx);
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.pin_planners.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return panel;
        }

        let shell = cx.entity().downgrade();
        let shared = self.shared.clone();
        let panel = cx.new(|cx| PinPlannerPanel::new(shared, shell, window, cx));
        let focus = panel.read(cx).focus_handle(cx);
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.pin_planners.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
        panel
    }

    pub(crate) fn open_timing_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TimingPanel> {
        alchitry_analytics::track("open_timing_analyzer");
        self.prune_closed_editor_panels(cx);
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.timing_panels.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return panel;
        }

        let shell = cx.entity().downgrade();
        let shared = self.shared.clone();
        let panel = cx.new(|cx| TimingPanel::new(shared, shell, window, cx));
        let focus = panel.read(cx).focus_handle(cx);
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.timing_panels.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
        panel
    }

    pub(crate) fn open_file_at_offset(
        &mut self,
        file: FileId,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorTabPanel>> {
        let departure = self.snapshot_current_editor_departure(window, cx);
        let panel = self.open_file_internal(file, false, window, cx)?;
        let editor = panel.read(cx).editor.clone();
        editor.update(cx, |state, cx| {
            let text = state.value();
            let mut target = offset.min(text.len());
            while target > 0 && !text.is_char_boundary(target) {
                target -= 1;
            }
            state.set_selected_range(target..target, cx);
        });
        self.record_editor_panel_visit(departure, &panel, true, cx);
        Some(panel)
    }

    pub(crate) fn open_captured_waveform(
        &mut self,
        report: TestReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SimulationPanel> {
        self.shared
            .simulation
            .borrow_mut()
            .push_captured_report(report);
        self.open_simulation_panel(window, cx)
    }

    pub(crate) fn open_file_path_at_line(
        &mut self,
        path: &Path,
        line_1_based: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = find_document_by_path(&self.shared, path) else {
            return;
        };
        self.open_file_at_line_col(file, line_1_based, None, window, cx);
    }

    pub(crate) fn open_file_at_line_col(
        &mut self,
        file: FileId,
        line_1_based: u32,
        col_1_based: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.open_file_internal(file, false, window, cx) {
            let editor = panel.read(cx).editor.clone();
            editor.update(cx, |state, cx| {
                let text = state.value().to_string();
                let target_line = line_1_based.saturating_sub(1) as usize;
                let mut offset = 0usize;
                let mut target_line_text = "";
                for (idx, line) in text.split('\n').enumerate() {
                    if idx == target_line {
                        target_line_text = line;
                        break;
                    }
                    offset += line.len() + 1;
                }
                if let Some(col_1_based) = col_1_based {
                    let target_col = col_1_based.saturating_sub(1) as usize;
                    let col_bytes: usize = target_line_text
                        .trim_end_matches('\r')
                        .chars()
                        .take(target_col)
                        .map(char::len_utf8)
                        .sum();
                    offset += col_bytes;
                }
                let offset = offset.min(state.text().len());
                state.set_selected_range(offset..offset, cx);
            });
            self.record_editor_panel_visit(departure, &panel, true, cx);
        }
    }

    pub(crate) fn open_file_at_range(
        &mut self,
        file: FileId,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorTabPanel>> {
        let departure = self.snapshot_current_editor_departure(window, cx);
        let panel = self.open_file_internal(file, false, window, cx)?;
        let editor = panel.read(cx).editor.clone();
        editor.update(cx, |state, cx| {
            let text = state.value().to_string();
            let mut start = range.start.min(text.len());
            while start > 0 && !text.is_char_boundary(start) {
                start -= 1;
            }
            let mut end = range.end.min(text.len()).max(start);
            while end > start && !text.is_char_boundary(end) {
                end -= 1;
            }
            state.set_selected_range(start..end, cx);
        });
        editor.focus_handle(cx).focus(window, cx);
        self.record_editor_panel_visit(departure, &panel, true, cx);
        Some(panel)
    }

    pub(crate) fn focus_active_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.active_editor_panel(window, cx) {
            panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        }
    }

    pub(crate) fn open_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette.update(cx, |palette, cx| {
            palette.open_mode(PaletteMode::QuickOpen, window, cx);
        });
    }

    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.command_palette.update(cx, |palette, cx| {
            palette.open_mode(PaletteMode::Commands, window, cx);
        });
    }

    pub(crate) fn open_project_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project_search_mode(false, window, cx);
    }

    pub(crate) fn open_project_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_project_search_mode(true, window, cx);
    }

    fn open_project_search_mode(
        &mut self,
        replace_mode: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_palette.update(cx, |palette, cx| {
            palette.close(false, window, cx);
        });
        let selected = self.active_editor_panel(window, cx).and_then(|panel| {
            let editor = panel.read(cx).editor.clone();
            if editor.focus_handle(cx).contains_focused(window, cx) {
                let selected = editor.read(cx).selected_text().to_string();
                (!selected.is_empty() && !selected.contains('\n')).then_some(selected)
            } else {
                None
            }
        });
        let search_id = PanelId::from(self.search_panel.entity_id());
        self.output_dock_area.update(cx, |area, cx| {
            area.select_panel(search_id, window, cx);
        });
        self.search_panel.update(cx, |panel, cx| {
            panel.activate_search(selected, replace_mode, window, cx);
        });
        cx.notify();
    }

    pub(crate) fn apply_project_replace_all(
        &mut self,
        query: &str,
        replacement: &str,
        options: ProjectSearchOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        let prior_texts = self.snapshot_tracked_document_texts();
        let outcome = {
            let mut documents = self.shared.documents.borrow_mut();
            replace_all_in_documents(&mut documents, query, replacement, options)?
        };
        self.remap_navigation_history_from_snapshots(&prior_texts, &outcome.modified_files);

        for &file in &outcome.modified_files {
            if let Some(document) = self.shared.documents.borrow().get(file).cloned()
                && let Some(session) = self.shared.session.borrow_mut().as_mut()
            {
                let _ = session.analysis.update_document(
                    document.id,
                    document.path,
                    document.text,
                    document.role,
                    document.revision,
                );
            }
            self.sync_document_views(file, window, cx);
        }

        if !outcome.modified_files.is_empty() {
            self.schedule_autosave(window, cx);
        }

        let summary = if outcome.replaced_occurrences == 0 {
            if outcome.skipped_readonly_matches > 0 {
                format!(
                    "No writable matches replaced ({} read-only {} skipped).",
                    outcome.skipped_readonly_matches,
                    if outcome.skipped_readonly_matches == 1 {
                        "match"
                    } else {
                        "matches"
                    }
                )
            } else {
                "No matches replaced.".to_owned()
            }
        } else {
            let occurrences = outcome.replaced_occurrences;
            let file_count = outcome.modified_files.len();
            let mut text = format!(
                "Replaced {occurrences} {} in {file_count} {}.",
                if occurrences == 1 {
                    "occurrence"
                } else {
                    "occurrences"
                },
                if file_count == 1 { "file" } else { "files" },
            );
            if outcome.skipped_readonly_matches > 0 {
                text.push_str(&format!(
                    " ({} read-only skipped)",
                    outcome.skipped_readonly_matches
                ));
            }
            text
        };

        *self.shared.status.borrow_mut() = summary.clone();
        self.notify_panels(cx);
        cx.notify();
        Ok(summary)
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
                    self.focused_non_editor_panel_id(window, cx)
                        .and_then(|panel_id| tree.find_panel_node(PanelId::from(panel_id)))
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
        let departure = self.snapshot_current_editor_departure(window, cx);
        self.dock_area.update(cx, |area, cx| {
            area.select_panel(next_panel, window, cx);
        });
        if let Some(panel) = self
            .editor_panels
            .iter()
            .find(|entry| PanelId::from(entry.panel.entity_id()) == next_panel)
            .map(|entry| entry.panel.clone())
        {
            let file = panel.read(cx).file;
            *self.shared.active_file.borrow_mut() = Some(file);
            panel.read(cx).editor.focus_handle(cx).focus(window, cx);
            self.on_active_file_changed(file, window, cx);
            self.record_editor_panel_visit(departure, &panel, false, cx);
        } else if let Some((panel_id, focus_handle)) = self
            .open_non_editor_panel_ids(cx)
            .into_iter()
            .find(|id| PanelId::from(*id) == next_panel)
            .and_then(|id| {
                self.non_editor_panel_focus_handle(id, cx)
                    .map(|focus| (id, focus))
            })
        {
            focus_handle.focus(window, cx);
            self.record_non_editor_panel_visit(departure, panel_id);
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

    pub(in crate::workspace) fn active_editor_panel(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> Option<Entity<EditorTabPanel>> {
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
        if let Some(focused) = self
            .register_interfaces
            .iter()
            .find(|panel| panel.read(cx).focus_handle(cx).contains_focused(window, cx))
            && let Some(node) = tree.find_panel_node(PanelId::from(focused.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.register_interfaces.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(focused) = self
            .hardware_debuggers
            .iter()
            .find(|panel| panel.read(cx).focus_handle(cx).contains_focused(window, cx))
            && let Some(node) = tree.find_panel_node(PanelId::from(focused.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.hardware_debuggers.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.simulation_panels.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.board_simulations.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.sv_preview_panels.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.pin_planners.last()
            && let Some(node) = tree.find_panel_node(PanelId::from(panel.entity_id()))
        {
            return Some(node);
        }
        if let Some(panel) = self.timing_panels.last()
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
                if let Some((ref changed, replacement_len)) = event.edit
                    && let Some(new_text) = this
                        .shared
                        .documents
                        .borrow()
                        .get(event.file)
                        .map(|doc| doc.text.clone())
                {
                    this.navigation_history.apply_text_edit(
                        event.file,
                        changed,
                        replacement_len,
                        &new_text,
                    );
                }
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
        self.open_file_internal(file, true, window, cx)
    }

    pub(super) fn open_file_internal(
        &mut self,
        file: FileId,
        record_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<EditorTabPanel>> {
        self.prune_closed_editor_panels(cx);
        let departure = record_history
            .then(|| self.snapshot_current_editor_departure(window, cx))
            .flatten();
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
            *self.shared.active_file.borrow_mut() = Some(file);
            self.on_active_file_changed(file, window, cx);
            let panel_id = PanelId::from(existing.entity_id());
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(panel_id, window, cx);
            });
            existing.read(cx).editor.focus_handle(cx).focus(window, cx);
            if record_history {
                self.record_editor_panel_visit(departure, &existing, false, cx);
            }
            cx.notify();
            return Some(existing);
        }

        if !self.sync_external_state_on_open(file, window, cx) {
            return None;
        }

        let target_group = self.find_editor_target_group(window, cx);
        let panel = self.create_editor_panel(file, window, cx)?;
        *self.shared.active_file.borrow_mut() = Some(file);
        self.on_active_file_changed(file, window, cx);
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
        if record_history {
            self.record_editor_panel_visit(departure, &panel, false, cx);
        }
        cx.notify();
        Some(panel)
    }

    pub(crate) fn open_serial_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        alchitry_analytics::track("open_serial_terminal");
        self.prune_closed_editor_panels(cx);
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.serial_terminals.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return;
        }

        let shell = cx.entity().downgrade();
        let panel = cx.new(|cx| SerialTerminalPanel::new(shell, window, cx));
        let focus = panel.read(cx).panel_focus_handle();
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
    }

    pub(crate) fn open_register_interface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        alchitry_analytics::track("open_register_interface");
        self.prune_closed_editor_panels(cx);
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.register_interfaces.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return;
        }

        let shell = cx.entity().downgrade();
        let shared = self.shared.clone();
        let panel = cx.new(|cx| RegisterInterfacePanel::new(shared, shell, window, cx));
        let focus = panel.read(cx).focus_handle(cx);
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.register_interfaces.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
    }

    pub(crate) fn open_hardware_debugger(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        alchitry_analytics::track("open_hardware_debugger");
        self.prune_closed_editor_panels(cx);
        let departure = self.snapshot_current_editor_departure(window, cx);
        if let Some(panel) = self.hardware_debuggers.first().cloned() {
            self.dock_area.update(cx, |area, cx| {
                area.select_panel(PanelId::from(panel.entity_id()), window, cx);
            });
            panel.read(cx).focus_handle(cx).focus(window, cx);
            self.record_non_editor_panel_visit(departure, panel.entity_id());
            cx.notify();
            return;
        }

        let shell = cx.entity().downgrade();
        let shared = self.shared.clone();
        let panel = cx.new(|cx| HardwareDebuggerPanel::new(shared, shell, window, cx));
        let focus = panel.read(cx).focus_handle(cx);
        self.register_non_editor_panel_focus(panel.entity_id(), focus, window, cx);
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
        self.hardware_debuggers.push(panel.clone());
        panel.read(cx).focus_handle(cx).focus(window, cx);
        self.record_non_editor_panel_visit(departure, panel.entity_id());
        cx.notify();
    }

    pub(crate) fn open_hardware_capture_waveform(
        &mut self,
        label: String,
        waveform: std::sync::Arc<alchitry_waveform::LoadedWaveform>,
        update_existing_key: Option<&str>,
        focus_waveform: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shared.simulation.borrow_mut().push_hardware_capture(
            label,
            waveform,
            update_existing_key,
        );
        if focus_waveform || self.simulation_panels.is_empty() {
            self.open_simulation_panel(window, cx);
        } else {
            for panel in &self.simulation_panels {
                panel.update(cx, |panel, cx| panel.on_simulation_updated(cx));
            }
        }
        cx.notify();
    }

    pub(in crate::workspace) fn split_editor(
        &mut self,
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
        let departure = self.snapshot_current_editor_departure(window, cx);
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
        self.record_editor_panel_visit(departure, &panel, false, cx);
        cx.notify();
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
        "RegisterInterfacePanel" => Some(SavedTab::RegisterInterface),
        "HardwareDebuggerPanel" => Some(SavedTab::HardwareDebugger),
        "SimulationPanel" => Some(SavedTab::Simulation),
        "PinPlannerPanel" => Some(SavedTab::PinPlanner),
        "TimingAnalyzerPanel" => Some(SavedTab::TimingAnalyzer),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use gpui_kit::{Axis, base::dock::PanelInfo, component::dock::PanelState, px};
    use serde_json::json;

    use super::{capture_saved_pane, capture_saved_tab};
    use crate::services::settings::{SavedPane, SavedPaneAxis, SavedPaneChild, SavedTab};

    fn editor_tab(path: &str) -> PanelState {
        PanelState {
            panel_name: "EditorTabPanel".to_owned(),
            children: Vec::new(),
            info: PanelInfo::panel(json!({ "path": path })),
        }
    }

    fn simple_panel(name: &str) -> PanelState {
        PanelState {
            panel_name: name.to_owned(),
            children: Vec::new(),
            info: PanelInfo::panel(json!({})),
        }
    }

    #[test]
    fn capture_saved_tab_maps_known_panels_and_ignores_unknown_or_empty() {
        assert_eq!(
            capture_saved_tab(&editor_tab("/tmp/top.luc")),
            Some(SavedTab::File {
                path: PathBuf::from("/tmp/top.luc"),
            })
        );
        assert_eq!(capture_saved_tab(&simple_panel("EditorTabPanel")), None);
        assert_eq!(
            capture_saved_tab(&simple_panel("SerialTerminalPanel")),
            Some(SavedTab::SerialTerminal)
        );
        assert_eq!(
            capture_saved_tab(&simple_panel("RegisterInterfacePanel")),
            Some(SavedTab::RegisterInterface)
        );
        assert_eq!(
            capture_saved_tab(&simple_panel("SimulationPanel")),
            Some(SavedTab::Simulation)
        );
        assert_eq!(
            capture_saved_tab(&simple_panel("PinPlannerPanel")),
            Some(SavedTab::PinPlanner)
        );
        assert_eq!(capture_saved_tab(&simple_panel("EmptyEditorPanel")), None);
    }

    #[test]
    fn capture_saved_pane_handles_empty_collapse_split_sizes_and_tab_remapping() {
        let empty_stack = PanelState {
            panel_name: "StackPanel".to_owned(),
            children: Vec::new(),
            info: PanelInfo::stack(Vec::new(), Axis::Horizontal),
        };
        assert_eq!(capture_saved_pane(&empty_stack), None);

        // TabPanel filters EmptyEditorPanel and remaps/clamps active_index.
        let tabs_remapped = PanelState {
            panel_name: "TabPanel".to_owned(),
            children: vec![
                simple_panel("EmptyEditorPanel"),
                editor_tab("/tmp/a.luc"),
                simple_panel("SerialTerminalPanel"),
            ],
            info: PanelInfo::tabs(2),
        };
        assert_eq!(
            capture_saved_pane(&tabs_remapped),
            Some(SavedPane::Tabs {
                tabs: vec![
                    SavedTab::File {
                        path: PathBuf::from("/tmp/a.luc")
                    },
                    SavedTab::SerialTerminal,
                ],
                active: 1,
            })
        );

        let tabs_clamped = PanelState {
            panel_name: "TabPanel".to_owned(),
            children: vec![editor_tab("/tmp/a.luc"), simple_panel("EmptyEditorPanel")],
            info: PanelInfo::tabs(1),
        };
        assert_eq!(
            capture_saved_pane(&tabs_clamped),
            Some(SavedPane::Tabs {
                tabs: vec![SavedTab::File {
                    path: PathBuf::from("/tmp/a.luc")
                }],
                active: 0,
            })
        );

        // Single valid child inside a StackPanel collapses directly to that child.
        let collapsed = PanelState {
            panel_name: "StackPanel".to_owned(),
            children: vec![
                PanelState {
                    panel_name: "TabPanel".to_owned(),
                    children: vec![simple_panel("EmptyEditorPanel")],
                    info: PanelInfo::tabs(0),
                },
                tabs_clamped.clone(),
            ],
            info: PanelInfo::stack(vec![px(100.), px(200.)], Axis::Vertical),
        };
        assert_eq!(
            capture_saved_pane(&collapsed),
            Some(SavedPane::Tabs {
                tabs: vec![SavedTab::File {
                    path: PathBuf::from("/tmp/a.luc")
                }],
                active: 0,
            })
        );

        // Non-positive and non-finite split sizes are filtered to None.
        let split = PanelState {
            panel_name: "StackPanel".to_owned(),
            children: vec![tabs_remapped, tabs_clamped],
            info: PanelInfo::stack(vec![px(0.0), px(320.0)], Axis::Horizontal),
        };
        assert_eq!(
            capture_saved_pane(&split),
            Some(SavedPane::Split {
                axis: SavedPaneAxis::Horizontal,
                children: vec![
                    SavedPaneChild {
                        pane: SavedPane::Tabs {
                            tabs: vec![
                                SavedTab::File {
                                    path: PathBuf::from("/tmp/a.luc")
                                },
                                SavedTab::SerialTerminal,
                            ],
                            active: 1,
                        },
                        size: None,
                    },
                    SavedPaneChild {
                        pane: SavedPane::Tabs {
                            tabs: vec![SavedTab::File {
                                path: PathBuf::from("/tmp/a.luc")
                            }],
                            active: 0,
                        },
                        size: Some(320.0),
                    },
                ],
            })
        );
    }

    #[test]
    fn select_tabs_to_close_handles_all_scopes_and_edge_positions() {
        use gpui_kit::component::dock::PanelId;

        use super::{TabCloseScope, select_tabs_to_close};

        let a = PanelId::from_u64(1);
        let b = PanelId::from_u64(2);
        let c = PanelId::from_u64(3);
        let d = PanelId::from_u64(4);
        let missing = PanelId::from_u64(99);
        let tabs = [a, b, c, d];

        assert_eq!(
            select_tabs_to_close(&tabs, b, TabCloseScope::Single),
            vec![b]
        );
        assert_eq!(
            select_tabs_to_close(&tabs, b, TabCloseScope::Others),
            vec![a, c, d]
        );
        assert_eq!(
            select_tabs_to_close(&tabs, b, TabCloseScope::All),
            vec![a, b, c, d]
        );
        assert_eq!(select_tabs_to_close(&tabs, b, TabCloseScope::Left), vec![a]);
        assert_eq!(
            select_tabs_to_close(&tabs, b, TabCloseScope::Right),
            vec![c, d]
        );

        assert!(select_tabs_to_close(&tabs, a, TabCloseScope::Left).is_empty());
        assert!(select_tabs_to_close(&tabs, d, TabCloseScope::Right).is_empty());
        assert!(select_tabs_to_close(&[a], a, TabCloseScope::Others).is_empty());
        assert_eq!(select_tabs_to_close(&[a], a, TabCloseScope::All), vec![a]);
        assert!(select_tabs_to_close(&tabs, missing, TabCloseScope::All).is_empty());
    }
}
