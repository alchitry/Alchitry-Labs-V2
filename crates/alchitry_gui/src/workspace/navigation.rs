use std::ops::Range;

use alchitry_diagnostics::FileId;
use gpui_kit::EntityId;

use crate::panels::editor::map_offset_across_edit;

/// Maximum number of locations/tabs retained in navigation history.
const MAX_NAVIGATION_HISTORY: usize = 100;

/// Minimum line distance moved via keyboard/editing before departing an editor
/// location causes the departing line to be pushed as its own history entry
/// rather than updating the tip entry in place.
const DEPART_LINE_THRESHOLD: usize = 10;

/// A recorded position in an editor tab for Back / Forward navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NavigationLocation {
    pub(crate) file: FileId,
    /// Specific editor tab panel where this location was visited, when known.
    /// Allows returning to the exact split pane when the same file is open in
    /// multiple panes.
    pub(crate) panel_id: Option<EntityId>,
    /// UTF-8 byte offset of the caret in the document.
    pub(crate) offset: usize,
    /// 0-based line number corresponding to `offset`.
    pub(crate) line: usize,
    /// True when the user explicitly clicked this location or jumped to a
    /// specific offset/line/range (e.g. Go to Definition, Search, Diagnostics).
    /// False for implicit tab activations (switching tabs, opening a file,
    /// splitting a pane) so the first explicit click inside that tab refines
    /// the entry in place instead of leaving an extra stop at the tab's prior
    /// cursor position.
    pub(crate) explicit: bool,
}

impl NavigationLocation {
    pub(crate) fn same_line_spot(&self, other: &Self) -> bool {
        self.file == other.file && self.panel_id == other.panel_id && self.line == other.line
    }

    fn same_panel(&self, other: &Self) -> bool {
        self.file == other.file
            && (self.panel_id == other.panel_id
                || self.panel_id.is_none()
                || other.panel_id.is_none())
    }
}

/// An entry in the workspace navigation history: either an editor cursor
/// location or a non-editor center-dock tab panel (Register Interface, Serial
/// Terminal, Hardware Debugger, Simulation, Pin Planner, Timing Analyzer, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavigationEntry {
    Editor(NavigationLocation),
    Panel(EntityId),
}

impl NavigationEntry {
    pub(crate) fn same_spot(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Editor(a), Self::Editor(b)) => a.same_line_spot(b),
            (Self::Panel(a), Self::Panel(b)) => a == b,
            _ => false,
        }
    }
}

/// Linear browser/IDE-style workspace navigation history with Back / Forward cursor.
#[derive(Debug, Default)]
pub(crate) struct NavigationHistory {
    entries: Vec<NavigationEntry>,
    current: Option<usize>,
}

impl NavigationHistory {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.current = None;
    }

    pub(crate) fn current(&self) -> Option<&NavigationEntry> {
        self.current.and_then(|idx| self.entries.get(idx))
    }

    pub(crate) fn has_file(&self, file: FileId) -> bool {
        self.entries
            .iter()
            .any(|entry| matches!(entry, NavigationEntry::Editor(loc) if loc.file == file))
    }

    pub(crate) fn tracked_files(&self) -> Vec<FileId> {
        let mut files = Vec::new();
        for entry in &self.entries {
            if let NavigationEntry::Editor(loc) = entry
                && !files.contains(&loc.file)
            {
                files.push(loc.file);
            }
        }
        files
    }

    #[cfg(test)]
    pub(crate) fn entries(&self) -> &[NavigationEntry] {
        &self.entries
    }

    #[cfg(test)]
    pub(crate) fn current_index(&self) -> Option<usize> {
        self.current
    }

    fn is_at_tip(&self) -> bool {
        self.current
            .is_some_and(|idx| idx + 1 == self.entries.len())
    }

    /// Record the editor cursor position we are leaving right before a click,
    /// tab switch, or programmatic jump.
    pub(crate) fn record_departure(&mut self, mut location: NavigationLocation) {
        location.explicit = true;
        let Some(idx) = self.current else {
            self.entries.push(NavigationEntry::Editor(location));
            self.current = Some(0);
            return;
        };

        let at_tip = self.is_at_tip();
        if let Some(NavigationEntry::Editor(cur)) = self.entries.get_mut(idx)
            && cur.same_panel(&location)
        {
            if cur.panel_id.is_none() {
                cur.panel_id = location.panel_id;
            }
            if cur.line == location.line {
                cur.offset = location.offset;
                return;
            }
            if !cur.explicit {
                if at_tip {
                    let moved_far = location.line.abs_diff(cur.line) >= DEPART_LINE_THRESHOLD;
                    cur.offset = location.offset;
                    cur.line = location.line;
                    if moved_far {
                        cur.explicit = true;
                    }
                }
                return;
            }
            if location.line.abs_diff(cur.line) < DEPART_LINE_THRESHOLD {
                if at_tip {
                    cur.offset = location.offset;
                    cur.line = location.line;
                }
                return;
            }
        }

        self.push_entry(NavigationEntry::Editor(location));
    }

    /// Record an explicit visit (mouse click in an editor, programmatic jump
    /// destination), an implicit editor tab activation (`explicit == false`),
    /// or a non-editor center-dock tab activation.
    pub(crate) fn record_visit(&mut self, entry: NavigationEntry) {
        let Some(idx) = self.current else {
            self.entries.push(entry);
            self.current = Some(0);
            return;
        };

        match (self.entries.get_mut(idx), &entry) {
            (Some(NavigationEntry::Panel(cur_id)), NavigationEntry::Panel(next_id))
                if cur_id == next_id =>
            {
                return;
            }
            (Some(NavigationEntry::Editor(cur)), NavigationEntry::Editor(location))
                if cur.same_panel(location) =>
            {
                if cur.line == location.line {
                    if cur.panel_id.is_none() {
                        cur.panel_id = location.panel_id;
                    }
                    cur.offset = location.offset;
                    cur.explicit |= location.explicit;
                    return;
                }
                if !cur.explicit && location.explicit {
                    self.entries.truncate(idx + 1);
                    if let Some(NavigationEntry::Editor(cur)) = self.entries.get_mut(idx) {
                        if cur.panel_id.is_none() {
                            cur.panel_id = location.panel_id;
                        }
                        cur.offset = location.offset;
                        cur.line = location.line;
                        cur.explicit = true;
                    }
                    return;
                }
            }
            _ => {}
        }

        self.push_entry(entry);
    }

    fn push_entry(&mut self, entry: NavigationEntry) {
        if let Some(idx) = self.current {
            self.entries.truncate(idx + 1);
        }
        self.entries.push(entry);
        if self.entries.len() > MAX_NAVIGATION_HISTORY {
            let overflow = self.entries.len() - MAX_NAVIGATION_HISTORY;
            self.entries.drain(0..overflow);
        }
        self.current = Some(self.entries.len() - 1);
    }

    /// Prune entries that are no longer valid (deleted files or closed
    /// non-editor tabs) and collapse any newly adjacent duplicate entries while
    /// preserving `current`.
    pub(crate) fn prune_invalid(&mut self, mut is_valid: impl FnMut(&NavigationEntry) -> bool) {
        let Some(old_current) = self.current else {
            self.entries.clear();
            return;
        };

        let mut kept: Vec<NavigationEntry> = Vec::with_capacity(self.entries.len());
        let mut new_current: Option<usize> = None;

        for (old_idx, entry) in self.entries.drain(..).enumerate() {
            if !is_valid(&entry) {
                continue;
            }
            if kept.last().is_some_and(|prev| prev.same_spot(&entry)) {
                // Merge adjacent duplicate while keeping the later offset and
                // preserving whether either entry was explicit.
                if let (Some(NavigationEntry::Editor(last)), NavigationEntry::Editor(next)) =
                    (kept.last_mut(), &entry)
                {
                    last.offset = next.offset;
                    last.explicit |= next.explicit;
                }
                if old_idx <= old_current {
                    new_current = Some(kept.len() - 1);
                }
                continue;
            }
            kept.push(entry);
            if old_idx <= old_current {
                new_current = Some(kept.len() - 1);
            }
        }

        self.entries = kept;
        self.current = if self.entries.is_empty() {
            None
        } else {
            Some(new_current.unwrap_or(0))
        };
    }

    /// Step backward to the previous distinct valid entry.
    #[cfg(test)]
    pub(crate) fn step_back(
        &mut self,
        is_valid: impl FnMut(&NavigationEntry) -> bool,
    ) -> Option<NavigationEntry> {
        self.prune_invalid(is_valid);
        self.step_back_pruned()
    }

    /// Step backward to the previous distinct entry assuming `prune_invalid`
    /// has already been run.
    pub(crate) fn step_back_pruned(&mut self) -> Option<NavigationEntry> {
        let idx = self.current?;
        if idx == 0 {
            return None;
        }
        let origin = self.entries[idx].clone();
        for candidate in (0..idx).rev() {
            if !self.entries[candidate].same_spot(&origin) {
                self.current = Some(candidate);
                return Some(self.entries[candidate].clone());
            }
        }
        None
    }

    /// Step forward to the next distinct valid entry.
    #[cfg(test)]
    pub(crate) fn step_forward(
        &mut self,
        is_valid: impl FnMut(&NavigationEntry) -> bool,
    ) -> Option<NavigationEntry> {
        self.prune_invalid(is_valid);
        self.step_forward_pruned()
    }

    /// Step forward to the next distinct entry assuming `prune_invalid`
    /// has already been run.
    pub(crate) fn step_forward_pruned(&mut self) -> Option<NavigationEntry> {
        let idx = self.current?;
        if idx + 1 >= self.entries.len() {
            return None;
        }
        let origin = self.entries[idx].clone();
        for candidate in (idx + 1)..self.entries.len() {
            if !self.entries[candidate].same_spot(&origin) {
                self.current = Some(candidate);
                return Some(self.entries[candidate].clone());
            }
        }
        None
    }

    /// Update the current editor entry after resolving/clamping its panel and
    /// offset during a navigation jump (e.g. when a closed tab was reopened
    /// with a new `EntityId` or the file shrunk).
    pub(crate) fn update_current_resolved(
        &mut self,
        panel_id: EntityId,
        offset: usize,
        line: usize,
    ) {
        if let Some(idx) = self.current
            && let Some(NavigationEntry::Editor(entry)) = self.entries.get_mut(idx)
        {
            entry.panel_id = Some(panel_id);
            entry.offset = offset;
            entry.line = line;
        }
    }

    /// Remove all entries belonging to a deleted file.
    pub(crate) fn remove_file(&mut self, file: FileId) {
        self.prune_invalid(
            |entry| !matches!(entry, NavigationEntry::Editor(loc) if loc.file == file),
        );
    }

    /// Adjust recorded offsets and line numbers for `file` after an in-place
    /// document edit.
    pub(crate) fn apply_text_edit(
        &mut self,
        file: FileId,
        changed: &Range<usize>,
        replacement_len: usize,
        new_text: &str,
    ) {
        for entry in &mut self.entries {
            let NavigationEntry::Editor(loc) = entry else {
                continue;
            };
            if loc.file != file {
                continue;
            }
            let mapped = map_offset_across_edit(changed, replacement_len, new_text, loc.offset);
            loc.offset = mapped;
            loc.line = new_text[..mapped].bytes().filter(|&b| b == b'\n').count();
        }
    }
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::FileId;
    use gpui_kit::EntityId;

    use super::{MAX_NAVIGATION_HISTORY, NavigationEntry, NavigationHistory, NavigationLocation};

    fn loc(file: u32, panel: Option<u64>, offset: usize, line: usize) -> NavigationLocation {
        NavigationLocation {
            file: FileId(file),
            panel_id: panel.map(EntityId::from),
            offset,
            line,
            explicit: true,
        }
    }

    fn ed(file: u32, panel: Option<u64>, offset: usize, line: usize) -> NavigationEntry {
        NavigationEntry::Editor(loc(file, panel, offset, line))
    }

    fn tentative(file: u32, panel: Option<u64>, offset: usize, line: usize) -> NavigationLocation {
        NavigationLocation {
            file: FileId(file),
            panel_id: panel.map(EntityId::from),
            offset,
            line,
            explicit: false,
        }
    }

    fn panel(id: u64) -> NavigationEntry {
        NavigationEntry::Panel(EntityId::from(id))
    }

    #[test]
    fn back_and_forward_walk_recorded_locations_and_truncate_on_branch() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 0, 0));
        history.record_visit(ed(1, Some(10), 40, 3));
        history.record_visit(ed(2, Some(20), 15, 1));

        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 40, 3)));
        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 0, 0)));
        assert_eq!(history.step_back(|_| true), None);

        assert_eq!(history.step_forward(|_| true), Some(ed(1, Some(10), 40, 3)));
        // Branching from the middle truncates forward history.
        history.record_visit(ed(3, Some(30), 8, 2));
        assert_eq!(history.step_forward(|_| true), None);
        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 40, 3)));
        assert_eq!(history.step_forward(|_| true), Some(ed(3, Some(30), 8, 2)));
    }

    #[test]
    fn same_line_click_coalesces_without_truncating_forward_history() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 0, 0));
        history.record_visit(ed(1, Some(10), 50, 5));
        history.record_visit(ed(1, Some(10), 120, 12));

        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 50, 5)));
        // Clicking another column on the same line updates offset in-place
        // without dropping the forward entry at line 12.
        history.record_visit(ed(1, Some(10), 58, 5));
        assert_eq!(history.current(), Some(&ed(1, Some(10), 58, 5)));
        assert_eq!(
            history.step_forward(|_| true),
            Some(ed(1, Some(10), 120, 12))
        );
    }

    #[test]
    fn same_file_in_different_split_panes_are_distinct_entries() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 20, 2));
        history.record_visit(ed(1, Some(11), 20, 2));

        assert_eq!(history.entries().len(), 2);
        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 20, 2)));
        assert_eq!(history.step_forward(|_| true), Some(ed(1, Some(11), 20, 2)));
    }

    #[test]
    fn departure_updates_tip_for_small_moves_and_pushes_for_large_moves() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 10, 1));
        // Small keyboard move (3 lines) updates tip in place before switching.
        history.record_departure(loc(1, Some(10), 40, 4));
        history.record_visit(ed(2, Some(20), 0, 0));
        assert_eq!(
            history.entries(),
            &[ed(1, Some(10), 40, 4), ed(2, Some(20), 0, 0)]
        );

        // Large keyboard move (25 lines) records the departing line as its own step.
        history.record_departure(loc(2, Some(20), 250, 25));
        history.record_visit(ed(3, Some(30), 0, 0));
        assert_eq!(
            history.entries(),
            &[
                ed(1, Some(10), 40, 4),
                ed(2, Some(20), 0, 0),
                ed(2, Some(20), 250, 25),
                ed(3, Some(30), 0, 0),
            ]
        );
    }

    #[test]
    fn remove_file_prunes_entries_and_collapses_adjacent_duplicates() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 10, 1));
        history.record_visit(ed(2, Some(20), 20, 2));
        history.record_visit(ed(1, Some(10), 12, 1));
        history.record_visit(ed(3, Some(30), 30, 3));

        history.remove_file(FileId(2));
        // The two FileId(1) line-1 entries became adjacent and collapsed into one.
        assert_eq!(
            history.entries(),
            &[ed(1, Some(10), 12, 1), ed(3, Some(30), 30, 3)]
        );
        assert_eq!(history.current_index(), Some(1));
        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 12, 1)));
    }

    #[test]
    fn apply_text_edit_shifts_saved_offsets_and_lines() {
        let mut history = NavigationHistory::default();
        // Original text: "line0\nline1\nline2\n"
        // offset 12 -> start of "line2" (line 2)
        history.record_visit(ed(1, Some(10), 12, 2));
        history.record_visit(ed(1, Some(10), 0, 0));

        // Insert two lines at offset 0: "newA\nnewB\n" (10 bytes)
        let new_text = "newA\nnewB\nline0\nline1\nline2\n";
        history.apply_text_edit(FileId(1), &(0..0), 10, new_text);

        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 22, 4)));
    }

    #[test]
    fn first_explicit_click_refines_tentative_tab_activation() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 40, 4));
        // Switching to tab 2 records a tentative entry at its default cursor.
        history.record_visit(NavigationEntry::Editor(tentative(2, Some(20), 0, 0)));
        // Clicking line 15 in tab 2 refines the tentative entry instead of
        // leaving an unwanted stop at line 0.
        history.record_departure(tentative(2, Some(20), 0, 0));
        history.record_visit(ed(2, Some(20), 150, 15));

        assert_eq!(
            history.entries(),
            &[ed(1, Some(10), 40, 4), ed(2, Some(20), 150, 15)]
        );
        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 40, 4)));
    }

    #[test]
    fn non_editor_panels_interleave_with_editors_and_prune_when_closed() {
        let mut history = NavigationHistory::default();
        history.record_visit(ed(1, Some(10), 40, 4));
        history.record_visit(panel(99));
        // Repeated activation of the same non-editor panel is a no-op.
        history.record_visit(panel(99));
        history.record_visit(ed(2, Some(20), 80, 8));

        assert_eq!(
            history.entries(),
            &[ed(1, Some(10), 40, 4), panel(99), ed(2, Some(20), 80, 8)]
        );
        assert_eq!(history.step_back(|_| true), Some(panel(99)));
        assert_eq!(history.step_back(|_| true), Some(ed(1, Some(10), 40, 4)));
        assert_eq!(history.step_forward(|_| true), Some(panel(99)));
        assert_eq!(history.step_forward(|_| true), Some(ed(2, Some(20), 80, 8)));

        // If panel 99 is closed, stepping back skips it cleanly.
        assert_eq!(
            history.step_back(
                |entry| !matches!(entry, NavigationEntry::Panel(id) if *id == EntityId::from(99))
            ),
            Some(ed(1, Some(10), 40, 4))
        );
    }

    #[test]
    fn history_respects_maximum_capacity() {
        let mut history = NavigationHistory::default();
        for i in 0..(MAX_NAVIGATION_HISTORY + 25) {
            history.record_visit(ed(1, Some(10), i * 10, i));
        }
        assert_eq!(history.entries().len(), MAX_NAVIGATION_HISTORY);
        assert_eq!(history.current_index(), Some(MAX_NAVIGATION_HISTORY - 1));
        assert_eq!(history.entries().first(), Some(&ed(1, Some(10), 250, 25)));
    }
}
