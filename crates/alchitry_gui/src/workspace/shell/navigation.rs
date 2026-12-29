use std::collections::HashMap;

use alchitry_diagnostics::FileId;
use gpui_kit::{
    component::dock::{DockPlacement, PaneRef, PanelId},
    *,
};

use crate::{
    panels::{EditorTabPanel, editor::minimal_text_edit},
    workspace::navigation::{NavigationEntry, NavigationLocation},
};

use super::WorkspaceShell;

impl WorkspaceShell {
    pub(super) fn can_handle_mouse_navigation(&self, cx: &App) -> bool {
        !self.dialog_modal_blocked()
            && self.rename_target_file.is_none()
            && self.references_overlay.is_none()
            && !self.command_palette.read(cx).is_open()
            && !self.board_picker_open
            && !self.backend_picker_open
            && self
                .load_status
                .as_ref()
                .is_none_or(|load| !load.popover_open)
            && self.editor_panels.iter().all(|entry| {
                let panel = entry.panel.read(cx);
                panel.rename_symbol.is_none() && panel.code_actions_menu.is_none()
            })
    }

    pub(crate) fn snapshot_tracked_document_texts(&self) -> HashMap<FileId, String> {
        let tracked = self.navigation_history.tracked_files();
        if tracked.is_empty() {
            return HashMap::new();
        }
        let documents = self.shared.documents.borrow();
        tracked
            .into_iter()
            .filter_map(|file| Some((file, documents.get(file)?.text.clone())))
            .collect()
    }

    pub(crate) fn remap_navigation_history_for_text_change(
        &mut self,
        file: FileId,
        old_text: &str,
        new_text: &str,
    ) {
        if !self.navigation_history.has_file(file) {
            return;
        }
        if let Some((changed, replacement)) = minimal_text_edit(old_text, new_text) {
            self.navigation_history
                .apply_text_edit(file, &changed, replacement.len(), new_text);
        }
    }

    pub(crate) fn remap_navigation_history_from_snapshots(
        &mut self,
        prior_texts: &HashMap<FileId, String>,
        modified_files: &[FileId],
    ) {
        if prior_texts.is_empty() {
            return;
        }
        for &file in modified_files {
            let Some(old_text) = prior_texts.get(&file) else {
                continue;
            };
            let new_text = self
                .shared
                .documents
                .borrow()
                .get(file)
                .map(|doc| doc.text.clone());
            if let Some(new_text) = new_text {
                self.remap_navigation_history_for_text_change(file, old_text, &new_text);
            }
        }
    }

    pub(crate) fn notify_non_editor_panel_activated(
        shell: WeakEntity<Self>,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.on_non_editor_panel_activated(panel_id, window, cx);
            });
        });
    }

    pub(super) fn register_non_editor_panel_focus(
        &mut self,
        panel_id: EntityId,
        focus_handle: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.on_focus_in(&focus_handle, window, move |_, window, cx| {
            Self::notify_non_editor_panel_activated(cx.entity().downgrade(), panel_id, window, cx);
        });
        self.non_editor_focus_subscriptions
            .insert(panel_id, subscription);
    }

    pub(super) fn editor_panel_location(
        &self,
        panel: &Entity<EditorTabPanel>,
        explicit: bool,
        cx: &App,
    ) -> NavigationLocation {
        let panel_ref = panel.read(cx);
        let state = panel_ref.editor.read(cx);
        NavigationLocation {
            file: panel_ref.file,
            panel_id: Some(panel.entity_id()),
            offset: state.cursor(),
            line: state.cursor_position().line as usize,
            explicit,
        }
    }

    pub(crate) fn snapshot_focused_editor_excluding(
        &self,
        excluded_panel: Option<EntityId>,
        window: &Window,
        cx: &App,
    ) -> Option<NavigationLocation> {
        self.editor_panels
            .iter()
            .find(|entry| {
                Some(entry.panel.entity_id()) != excluded_panel
                    && entry
                        .panel
                        .read(cx)
                        .editor
                        .focus_handle(cx)
                        .contains_focused(window, cx)
            })
            .map(|entry| self.editor_panel_location(&entry.panel, true, cx))
    }

    pub(super) fn snapshot_current_editor_departure(
        &mut self,
        window: &Window,
        cx: &App,
    ) -> Option<NavigationLocation> {
        if self.suppressing_navigation_history {
            return None;
        }
        self.prune_closed_editor_panels(cx);
        let panel = self
            .editor_panels
            .iter()
            .find(|entry| {
                entry
                    .panel
                    .read(cx)
                    .editor
                    .focus_handle(cx)
                    .contains_focused(window, cx)
            })
            .map(|entry| entry.panel.clone())
            .or_else(|| {
                let NavigationEntry::Editor(cur) = self.navigation_history.current()? else {
                    return None;
                };
                let panel_id = cur.panel_id?;
                self.editor_panels
                    .iter()
                    .find(|entry| {
                        entry.panel.entity_id() == panel_id && entry.panel.read(cx).file == cur.file
                    })
                    .map(|entry| entry.panel.clone())
            })?;
        Some(self.editor_panel_location(&panel, true, cx))
    }

    pub(crate) fn record_editor_click(
        &mut self,
        origin: Option<NavigationLocation>,
        target: NavigationLocation,
    ) {
        if self.suppressing_navigation_history {
            return;
        }
        if let Some(origin) = origin {
            self.navigation_history.record_departure(origin);
        }
        self.navigation_history
            .record_visit(NavigationEntry::Editor(target));
    }

    pub(super) fn record_editor_panel_visit(
        &mut self,
        departure: Option<NavigationLocation>,
        panel: &Entity<EditorTabPanel>,
        explicit: bool,
        cx: &App,
    ) {
        if self.suppressing_navigation_history {
            return;
        }
        if let Some(departure) = departure {
            self.navigation_history.record_departure(departure);
        }
        let loc = self.editor_panel_location(panel, explicit, cx);
        self.navigation_history
            .record_visit(NavigationEntry::Editor(loc));
    }

    pub(super) fn record_non_editor_panel_visit(
        &mut self,
        departure: Option<NavigationLocation>,
        panel_id: EntityId,
    ) {
        if self.suppressing_navigation_history {
            return;
        }
        if let Some(departure) = departure {
            self.navigation_history.record_departure(departure);
        }
        self.navigation_history
            .record_visit(NavigationEntry::Panel(panel_id));
    }

    fn record_previous_editor_departure_if_any(&mut self, next_panel_id: EntityId, cx: &App) {
        if let Some(NavigationEntry::Editor(prev)) = self.navigation_history.current().cloned()
            && let Some(prev_panel_id) = prev.panel_id
            && prev_panel_id != next_panel_id
            && let Some(prev_panel) = self
                .editor_panels
                .iter()
                .find(|entry| {
                    entry.panel.entity_id() == prev_panel_id
                        && entry.panel.read(cx).file == prev.file
                })
                .map(|entry| entry.panel.clone())
        {
            let departure = self.editor_panel_location(&prev_panel, true, cx);
            self.navigation_history.record_departure(departure);
        }
    }

    pub(crate) fn on_editor_panel_activated(
        &mut self,
        panel_id: EntityId,
        file: FileId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.on_active_file_changed(file, window, cx);
        if self.suppressing_navigation_history {
            return;
        }
        self.prune_closed_editor_panels(cx);
        let Some(panel) = self
            .editor_panels
            .iter()
            .find(|entry| entry.panel.entity_id() == panel_id)
            .map(|entry| entry.panel.clone())
        else {
            return;
        };

        let another_editor_focused = self.editor_panels.iter().any(|entry| {
            entry.panel.entity_id() != panel_id
                && entry
                    .panel
                    .read(cx)
                    .editor
                    .focus_handle(cx)
                    .contains_focused(window, cx)
        });
        if another_editor_focused
            || self.has_focused_non_editor_center_panel(None, window, cx)
            || !self.is_panel_active_in_dock(panel_id, cx)
        {
            return;
        }

        // Refocusing or re-activating the exact panel already at the history
        // cursor (e.g. after alt-tab or completing a Back/Forward jump) must
        // not mutate or truncate forward history.
        if matches!(
            self.navigation_history.current(),
            Some(NavigationEntry::Editor(cur))
                if cur.file == file && cur.panel_id == Some(panel_id)
        ) {
            return;
        }

        self.record_previous_editor_departure_if_any(panel_id, cx);

        let loc = self.editor_panel_location(&panel, false, cx);
        self.navigation_history
            .record_visit(NavigationEntry::Editor(loc));
    }

    pub(super) fn on_non_editor_panel_activated(
        &mut self,
        panel_id: EntityId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.suppressing_navigation_history {
            return;
        }
        self.prune_closed_editor_panels(cx);
        if !self.has_open_non_editor_panel(panel_id, cx)
            || !self.is_panel_active_in_dock(panel_id, cx)
        {
            return;
        }
        let another_editor_focused = self.editor_panels.iter().any(|entry| {
            entry
                .panel
                .read(cx)
                .editor
                .focus_handle(cx)
                .contains_focused(window, cx)
        });
        let another_non_editor_focused =
            self.has_focused_non_editor_center_panel(Some(panel_id), window, cx);
        if another_editor_focused || another_non_editor_focused {
            return;
        }
        if self.navigation_history.current() == Some(&NavigationEntry::Panel(panel_id)) {
            return;
        }

        self.record_previous_editor_departure_if_any(panel_id, cx);
        self.navigation_history
            .record_visit(NavigationEntry::Panel(panel_id));
    }

    fn is_panel_active_in_dock(&self, panel_id: EntityId, cx: &App) -> bool {
        let target = PanelId::from(panel_id);
        let area = self.dock_area.read(cx);
        let Some(tree) = area.layout(DockPlacement::Center) else {
            return false;
        };
        let Some(node_id) = tree.find_panel_node(target) else {
            return false;
        };
        let Some(node) = tree.find_node(node_id) else {
            return false;
        };
        match node.kind() {
            PaneRef::Tabs { panels, active_ix } => panels.get(active_ix) == Some(&target),
            PaneRef::Split { .. } => false,
        }
    }

    fn visit_non_editor_panels(
        &self,
        cx: &App,
        mut f: impl FnMut(EntityId, FocusHandle, FocusHandle) -> bool,
    ) {
        for panel in &self.serial_terminals {
            let p = panel.read(cx);
            if !f(
                panel.entity_id(),
                p.panel_focus_handle(),
                p.focus_handle(cx),
            ) {
                return;
            }
        }
        for panel in &self.register_interfaces {
            let focus = panel.read(cx).focus_handle(cx);
            if !f(panel.entity_id(), focus.clone(), focus) {
                return;
            }
        }
        for panel in &self.hardware_debuggers {
            let focus = panel.read(cx).focus_handle(cx);
            if !f(panel.entity_id(), focus.clone(), focus) {
                return;
            }
        }
        for panel in &self.simulation_panels {
            let focus = panel.read(cx).focus_handle(cx);
            if !f(panel.entity_id(), focus.clone(), focus) {
                return;
            }
        }
        for panel in &self.board_simulations {
            let focus = panel.read(cx).focus_handle(cx);
            if !f(panel.entity_id(), focus.clone(), focus) {
                return;
            }
        }
        for panel in &self.sv_preview_panels {
            let p = panel.read(cx);
            if !f(
                panel.entity_id(),
                p.panel_focus_handle(),
                p.focus_handle(cx),
            ) {
                return;
            }
        }
        for panel in &self.pin_planners {
            let focus = panel.read(cx).focus_handle(cx);
            if !f(panel.entity_id(), focus.clone(), focus) {
                return;
            }
        }
        for panel in &self.timing_panels {
            let focus = panel.read(cx).focus_handle(cx);
            if !f(panel.entity_id(), focus.clone(), focus) {
                return;
            }
        }
    }

    pub(super) fn has_open_non_editor_panel(&self, panel_id: EntityId, cx: &App) -> bool {
        let mut found = false;
        self.visit_non_editor_panels(cx, |id, _, _| {
            if id == panel_id {
                found = true;
                false
            } else {
                true
            }
        });
        found
    }

    pub(super) fn non_editor_panel_focus_handle(
        &self,
        panel_id: EntityId,
        cx: &App,
    ) -> Option<FocusHandle> {
        let mut handle = None;
        self.visit_non_editor_panels(cx, |id, _, activate_focus| {
            if id == panel_id {
                handle = Some(activate_focus);
                false
            } else {
                true
            }
        });
        handle
    }

    pub(super) fn focused_non_editor_panel_id(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<EntityId> {
        let mut focused = None;
        self.visit_non_editor_panels(cx, |id, container_focus, activate_focus| {
            if container_focus.contains_focused(window, cx)
                || activate_focus.contains_focused(window, cx)
            {
                focused = Some(id);
                false
            } else {
                true
            }
        });
        focused
    }

    fn has_focused_non_editor_center_panel(
        &self,
        excluded: Option<EntityId>,
        window: &Window,
        cx: &App,
    ) -> bool {
        let mut focused = false;
        self.visit_non_editor_panels(cx, |id, container_focus, activate_focus| {
            if Some(id) != excluded
                && (container_focus.contains_focused(window, cx)
                    || activate_focus.contains_focused(window, cx))
            {
                focused = true;
                false
            } else {
                true
            }
        });
        focused
    }

    pub(super) fn prune_navigation_history(&mut self, cx: &App) {
        let shared = self.shared.clone();
        let open_editor_panels: Vec<(EntityId, FileId)> = self
            .editor_panels
            .iter()
            .map(|entry| (entry.panel.entity_id(), entry.panel.read(cx).file))
            .collect();
        let open_non_editor_panels = self.open_non_editor_panel_ids(cx);
        self.navigation_history.prune_invalid(|entry| match entry {
            NavigationEntry::Editor(loc) => {
                shared.documents.borrow().get(loc.file).is_some()
                    && match loc.panel_id {
                        Some(panel_id) => open_editor_panels
                            .iter()
                            .any(|&(id, file)| id == panel_id && file == loc.file),
                        None => open_editor_panels.iter().any(|&(_, file)| file == loc.file),
                    }
            }
            NavigationEntry::Panel(panel_id) => open_non_editor_panels.contains(panel_id),
        });
    }

    fn is_navigation_entry_valid(&self, entry: &NavigationEntry, cx: &App) -> bool {
        match entry {
            NavigationEntry::Editor(loc) => {
                self.shared.documents.borrow().get(loc.file).is_some()
                    && match loc.panel_id {
                        Some(panel_id) => self.editor_panels.iter().any(|entry| {
                            entry.panel.entity_id() == panel_id
                                && entry.panel.read(cx).file == loc.file
                        }),
                        None => self
                            .editor_panels
                            .iter()
                            .any(|entry| entry.panel.read(cx).file == loc.file),
                    }
            }
            NavigationEntry::Panel(panel_id) => self.has_open_non_editor_panel(*panel_id, cx),
        }
    }

    fn is_navigation_entry_visible(&self, entry: &NavigationEntry, cx: &App) -> bool {
        match entry {
            NavigationEntry::Editor(loc) => loc.panel_id.is_some_and(|panel_id| {
                self.editor_panels.iter().any(|entry| {
                    entry.panel.entity_id() == panel_id && entry.panel.read(cx).file == loc.file
                }) && self.is_panel_active_in_dock(panel_id, cx)
            }),
            NavigationEntry::Panel(panel_id) => {
                self.has_open_non_editor_panel(*panel_id, cx)
                    && self.is_panel_active_in_dock(*panel_id, cx)
            }
        }
    }

    pub(crate) fn navigate_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);

        if let Some(current) = self.navigation_history.current().cloned()
            && !self.is_navigation_entry_visible(&current, cx)
        {
            self.jump_to_navigation_entry(current, window, cx);
            return;
        }

        if let Some(target) = self.navigation_history.step_back_pruned() {
            self.jump_to_navigation_entry(target, window, cx);
        }
    }

    pub(crate) fn navigate_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prune_closed_editor_panels(cx);
        if let Some(target) = self.navigation_history.step_forward_pruned() {
            self.jump_to_navigation_entry(target, window, cx);
        }
    }

    pub(super) fn open_non_editor_panel_ids(&self, cx: &App) -> Vec<EntityId> {
        let mut ids = Vec::new();
        self.visit_non_editor_panels(cx, |id, _, _| {
            ids.push(id);
            true
        });
        ids
    }

    fn jump_to_navigation_entry(
        &mut self,
        target: NavigationEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_navigation_entry_valid(&target, cx) {
            return false;
        }
        match target {
            NavigationEntry::Editor(location) => {
                self.jump_to_navigation_location(location, window, cx)
            }
            NavigationEntry::Panel(panel_id) => self.jump_to_non_editor_panel(panel_id, window, cx),
        }
    }

    fn jump_to_non_editor_panel(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(focus_handle) = self.non_editor_panel_focus_handle(panel_id, cx) else {
            return false;
        };
        let was_suppressing = self.suppressing_navigation_history;
        self.suppressing_navigation_history = true;
        self.dock_area.update(cx, |area, cx| {
            area.select_panel(PanelId::from(panel_id), window, cx);
        });
        focus_handle.focus(window, cx);
        self.suppressing_navigation_history = was_suppressing;
        self.notify_panels(cx);
        cx.notify();
        true
    }

    fn jump_to_navigation_location(
        &mut self,
        target: NavigationLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let was_suppressing = self.suppressing_navigation_history;
        self.suppressing_navigation_history = true;

        let panel = target
            .panel_id
            .and_then(|panel_id| {
                self.editor_panels
                    .iter()
                    .find(|entry| {
                        entry.panel.entity_id() == panel_id
                            && entry.panel.read(cx).file == target.file
                    })
                    .map(|entry| entry.panel.clone())
            })
            .or_else(|| {
                self.editor_panels
                    .iter()
                    .find(|entry| entry.panel.read(cx).file == target.file)
                    .map(|entry| entry.panel.clone())
            });

        let Some(panel) = panel else {
            self.suppressing_navigation_history = was_suppressing;
            return false;
        };

        let panel_entity_id = panel.entity_id();
        self.dock_area.update(cx, |area, cx| {
            area.select_panel(PanelId::from(panel_entity_id), window, cx);
        });
        *self.shared.active_file.borrow_mut() = Some(target.file);
        self.on_active_file_changed(target.file, window, cx);

        panel.read(cx).stop_smooth_scroll();
        let editor = panel.read(cx).editor.clone();
        let (resolved_offset, resolved_line) = editor.update(cx, |state, cx| {
            let text = state.value();
            let mut clamped = target.offset.min(text.len());
            while clamped > 0 && !text.is_char_boundary(clamped) {
                clamped -= 1;
            }
            state.set_selected_range(clamped..clamped, cx);
            (state.cursor(), state.cursor_position().line as usize)
        });
        editor.focus_handle(cx).focus(window, cx);
        self.navigation_history.update_current_resolved(
            panel_entity_id,
            resolved_offset,
            resolved_line,
        );
        self.suppressing_navigation_history = was_suppressing;
        self.notify_panels(cx);
        cx.notify();
        true
    }
}
