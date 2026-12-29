//! Quick Fix & Code Actions controller and overlay rendering for `EditorTabPanel`.
use std::{collections::BTreeMap, ops::Range};

use alchitry_diagnostics::FileId;
use alchitry_project::{CodeActionKind, RenameTarget, WorkspaceCodeAction};
use gpui_kit::{
    base::input::{CodeActionProvider, RopeExt as _},
    component::input::EditorState,
    *,
};
use lsp_types::CodeAction;
use text_size::{TextRange, TextSize};

use crate::ui::{CodeActionRow, CodeActionsPopover};

use super::EditorTabPanel;

#[derive(Clone, Debug)]
pub(crate) enum CodeActionMenuItem {
    Workspace(WorkspaceCodeAction),
    RenameSymbol(RenameTarget),
}

impl CodeActionMenuItem {
    pub(crate) fn title(&self) -> String {
        match self {
            Self::Workspace(action) => action.title.clone(),
            Self::RenameSymbol(target) => {
                format!("Rename {} '{}'…", target.kind_label, target.current_name)
            }
        }
    }

    pub(crate) fn kind(&self) -> CodeActionKind {
        match self {
            Self::Workspace(action) => action.kind,
            Self::RenameSymbol(_) => CodeActionKind::Refactor,
        }
    }

    pub(crate) fn is_preferred(&self) -> bool {
        match self {
            Self::Workspace(action) => action.is_preferred,
            Self::RenameSymbol(_) => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CodeActionsMenu {
    pub(crate) anchor_range: Range<usize>,
    pub(crate) items: Vec<CodeActionMenuItem>,
    pub(crate) selected_index: usize,
    pub(crate) revision: u64,
}

#[cfg(test)]
impl CodeActionsMenu {
    pub(crate) fn titles(&self) -> Vec<String> {
        self.items.iter().map(CodeActionMenuItem::title).collect()
    }
}

/// Bridges `gpui_kit`'s `ToggleCodeActions` shortcut (`Alt+Enter`, `Cmd+.`,
/// `Ctrl+.`, etc.) into [`EditorTabPanel`]'s custom Quick Fix popover.
pub(crate) struct PanelCodeActionProvider {
    pub(crate) panel: WeakEntity<EditorTabPanel>,
}

impl CodeActionProvider for PanelCodeActionProvider {
    fn id(&self) -> SharedString {
        "alchitry-lucid-code-actions".into()
    }

    fn code_actions(
        &self,
        _state: Entity<EditorState>,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<anyhow::Result<Vec<CodeAction>>> {
        let panel = self.panel.clone();
        window.defer(cx, move |window, cx| {
            let _ = panel.update(cx, |panel, cx| {
                panel.open_code_actions_for_range(range, window, cx);
            });
        });
        // Keep the toolkit's built-in code action menu closed; the panel
        // renders its own Quick Fix popover.
        Task::ready(Ok(Vec::new()))
    }

    fn perform_code_action(
        &self,
        _state: Entity<EditorState>,
        _action: CodeAction,
        _push_to_history: bool,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        Task::ready(Ok(()))
    }
}

impl EditorTabPanel {
    #[cfg(test)]
    pub(crate) fn code_actions_menu(&self) -> Option<&CodeActionsMenu> {
        self.code_actions_menu.as_ref()
    }

    pub(crate) fn open_code_actions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let range = self.editor.read(cx).selected_range();
        self.open_code_actions_for_range(range, window, cx);
    }

    pub(crate) fn open_code_actions_for_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.shared.documents.borrow().get(self.file).cloned() else {
            return;
        };
        if document.read_only {
            *self.shared.status.borrow_mut() =
                "Quick fixes are unavailable for read-only files.".to_owned();
            cx.notify();
            return;
        }
        let text_len = document.text.len();
        let start = range.start.min(text_len);
        let end = range.end.min(text_len).max(start);
        let text_range = TextRange::new(
            TextSize::from(start.min(u32::MAX as usize) as u32),
            TextSize::from(end.min(u32::MAX as usize) as u32),
        );
        let cursor = self.editor.read(cx).cursor().min(text_len);
        let (actions_receiver, rename_receiver) = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            (
                session
                    .analysis
                    .code_actions_in_range(self.file, text_range, document.revision),
                session.analysis.prepare_rename(
                    self.file,
                    TextSize::from(cursor.min(u32::MAX as usize) as u32),
                    document.revision,
                ),
            )
        };
        let expected_revision = document.revision;
        let expected_generation = self.shared.generation.get();
        let file = self.file;
        let anchor_range = start..end;
        let shared = self.shared.clone();
        let panel = cx.entity().downgrade();
        self._code_actions_task = Some(window.spawn(cx, async move |cx| {
            let actions = match actions_receiver.recv().await {
                Ok(Ok(actions)) => actions,
                _ => return,
            };
            let rename_target = rename_receiver.recv().await.ok().and_then(Result::ok);
            let mut items: Vec<CodeActionMenuItem> = actions
                .into_iter()
                .map(CodeActionMenuItem::Workspace)
                .collect();
            if let Some(target) = rename_target {
                items.push(CodeActionMenuItem::RenameSymbol(target));
            }
            let _ = cx.update(|window, cx| {
                if shared.generation.get() != expected_generation {
                    return;
                }
                let current_revision = shared.documents.borrow().get(file).map(|doc| doc.revision);
                if current_revision != Some(expected_revision) {
                    return;
                }
                let _ = panel.update(cx, |panel, cx| {
                    panel.present_code_actions(anchor_range, items, expected_revision, window, cx);
                });
            });
        }));
    }

    fn present_code_actions(
        &mut self,
        anchor_range: Range<usize>,
        items: Vec<CodeActionMenuItem>,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_symbol_hover(cx);
        self.dismiss_rename_symbol(None, cx);
        if items.is_empty() {
            self.code_actions_menu = None;
            *self.shared.status.borrow_mut() =
                "No quick fixes or code actions available.".to_owned();
            cx.notify();
            return;
        }
        self.code_actions_menu = Some(CodeActionsMenu {
            anchor_range,
            items,
            selected_index: 0,
            revision,
        });
        window.focus(&self.code_actions_focus, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_code_actions(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self._code_actions_task = None;
        if self.code_actions_menu.take().is_some() {
            if let Some(window) = window {
                let focus_handle = self.editor.focus_handle(cx);
                window.focus(&focus_handle, cx);
            }
            cx.notify();
        }
    }

    fn move_code_action_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(menu) = self.code_actions_menu.as_mut() else {
            return;
        };
        let len = menu.items.len();
        if len == 0 {
            return;
        }
        let next = (menu.selected_index as isize + delta).rem_euclid(len as isize) as usize;
        if menu.selected_index != next {
            menu.selected_index = next;
            cx.notify();
        }
    }

    fn set_code_action_selection(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(menu) = self.code_actions_menu.as_mut()
            && index < menu.items.len()
            && menu.selected_index != index
        {
            menu.selected_index = index;
            cx.notify();
        }
    }

    fn activate_code_action_index(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.code_actions_menu.take() else {
            return;
        };
        let current_revision = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|doc| doc.revision);
        if current_revision != Some(menu.revision) {
            let focus_handle = self.editor.focus_handle(cx);
            window.focus(&focus_handle, cx);
            cx.notify();
            return;
        }
        match menu.items.into_iter().nth(index) {
            Some(CodeActionMenuItem::Workspace(action)) => {
                self.apply_code_action(action, window, cx);
            }
            Some(CodeActionMenuItem::RenameSymbol(target)) => {
                self.present_rename_symbol(target, menu.revision, window, cx);
            }
            None => {
                let focus_handle = self.editor.focus_handle(cx);
                window.focus(&focus_handle, cx);
                cx.notify();
            }
        }
    }

    pub(crate) fn apply_code_action(
        &mut self,
        action: WorkspaceCodeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let status = format!("Applied: {}", action.title);
        self.apply_workspace_edits(action.edits, status, window, cx);
    }

    pub(crate) fn apply_workspace_edits(
        &mut self,
        edits: Vec<(FileId, TextRange, String)>,
        status: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.code_actions_menu = None;
        self.dismiss_symbol_hover(cx);
        self.dismiss_rename_symbol(None, cx);

        let mut edits_by_file: BTreeMap<FileId, Vec<(TextRange, String)>> = BTreeMap::new();
        for (file, range, replacement) in edits {
            edits_by_file
                .entry(file)
                .or_default()
                .push((range, replacement));
        }

        for (file, edits) in edits_by_file {
            if file == self.file {
                let (old_text, old_cursor, old_scroll_y, old_line, line_height) = {
                    let state = self.editor.read(cx);
                    let old_text = state.value().to_string();
                    let old_cursor = state.cursor();
                    (
                        old_text.clone(),
                        old_cursor,
                        state.scroll_y_f64(),
                        old_text[..old_cursor.min(old_text.len())]
                            .bytes()
                            .filter(|byte| *byte == b'\n')
                            .count(),
                        f64::from(f32::from(
                            state.line_height().unwrap_or_else(|| window.line_height()),
                        )),
                    )
                };
                let (new_text, new_cursor) = apply_text_edits(&old_text, &edits, old_cursor);
                if let Some((changed_range, replacement)) =
                    super::formatting::minimal_text_edit(&old_text, &new_text)
                {
                    self.editor.update(cx, |state, cx| {
                        let rope = state.text();
                        let range_utf16 = rope.offset_to_offset_utf16(changed_range.start)
                            ..rope.offset_to_offset_utf16(changed_range.end);
                        state.replace_text_in_range(Some(range_utf16), &replacement, window, cx);
                        state.set_selected_range(new_cursor..new_cursor, cx);
                        let new_line = state.text().offset_to_position(new_cursor).line as f64;
                        state.set_scroll_y_f64(
                            (old_scroll_y - (new_line - old_line as f64) * line_height).min(0.0),
                            cx,
                        );
                    });
                    self.update_document(new_text, cx);
                }
            } else {
                let current_doc = self.shared.documents.borrow().get(file).cloned();
                let Some(doc) = current_doc else {
                    continue;
                };
                if doc.read_only {
                    continue;
                }
                let (new_text, _) = apply_text_edits(&doc.text, &edits, 0);
                if new_text != doc.text
                    && self
                        .shared
                        .documents
                        .borrow_mut()
                        .update_text(file, new_text.clone())
                {
                    let updated_doc = self.shared.documents.borrow().get(file).cloned();
                    if let Some(updated_doc) = updated_doc
                        && let Some(session) = self.shared.session.borrow().as_ref()
                    {
                        let _ = session.analysis.update_document(
                            updated_doc.id,
                            updated_doc.path.clone(),
                            new_text.clone(),
                            updated_doc.role,
                            updated_doc.revision,
                        );
                    }
                    let old_text = self
                        .shell
                        .upgrade()
                        .is_some_and(|shell| shell.read(cx).navigation_history.has_file(file))
                        .then_some(doc.text);
                    let shell = self.shell.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            if let Some(old_text) = old_text {
                                shell.remap_navigation_history_for_text_change(
                                    file, &old_text, &new_text,
                                );
                            }
                            shell.sync_document_views(file, window, cx);
                            shell.schedule_autosave(window, cx);
                        });
                    });
                }
            }
        }

        let focus_handle = self.editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        *self.shared.status.borrow_mut() = status;
        let shell = self.shell.clone();
        window.defer(cx, move |_, cx| {
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
        cx.notify();
    }

    pub(crate) fn render_code_actions_popover(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.code_actions_menu.as_ref()?;
        let state = self.editor.read(cx);
        let anchor_end = (menu.anchor_range.start + 1).min(state.text().len());
        let trigger = state
            .range_to_bounds(&(menu.anchor_range.start..anchor_end))
            .or_else(|| {
                let row = state
                    .text()
                    .offset_to_position(menu.anchor_range.start)
                    .line as usize;
                state.row_bounds(row)
            })?;
        let items: Vec<CodeActionRow> = menu
            .items
            .iter()
            .map(|item| CodeActionRow {
                title: item.title().into(),
                kind: item.kind(),
                is_preferred: item.is_preferred(),
            })
            .collect();
        let panel_select = cx.entity().downgrade();
        let panel_hover = cx.entity().downgrade();
        let panel_move = cx.entity().downgrade();
        let panel_dismiss = cx.entity().downgrade();
        Some(
            CodeActionsPopover::new(
                trigger,
                self.code_actions_focus.clone(),
                items,
                menu.selected_index,
                move |idx, window, cx| {
                    let _ = panel_select.update(cx, |panel, cx| {
                        panel.activate_code_action_index(idx, window, cx);
                    });
                },
                move |idx, cx| {
                    let _ = panel_hover.update(cx, |panel, cx| {
                        panel.set_code_action_selection(idx, cx);
                    });
                },
                move |delta, cx| {
                    let _ = panel_move.update(cx, |panel, cx| {
                        panel.move_code_action_selection(delta, cx);
                    });
                },
                move |window, cx| {
                    let _ = panel_dismiss.update(cx, |panel, cx| {
                        panel.dismiss_code_actions(Some(window), cx);
                    });
                },
            )
            .render(window, cx),
        )
    }
}

pub(super) fn apply_text_edits(
    source: &str,
    edits: &[(TextRange, String)],
    cursor: usize,
) -> (String, usize) {
    let mut sorted = edits.to_vec();
    sorted.sort_by(|a, b| {
        b.0.start()
            .cmp(&a.0.start())
            .then(b.0.end().cmp(&a.0.end()))
    });

    let mut out = source.to_owned();
    let mut new_cursor = cursor.min(out.len());
    for (range, replacement) in sorted {
        let start = usize::from(range.start()).min(out.len());
        let end = usize::from(range.end()).min(out.len()).max(start);
        if !out.is_char_boundary(start) || !out.is_char_boundary(end) {
            continue;
        }
        out.replace_range(start..end, &replacement);
        if end <= new_cursor {
            let delta = replacement.len() as isize - (end - start) as isize;
            new_cursor = (new_cursor as isize + delta).max(0) as usize;
        } else if start < new_cursor {
            new_cursor = start + replacement.len();
        }
    }
    let mut clamped = new_cursor.min(out.len());
    while clamped > 0 && !out.is_char_boundary(clamped) {
        clamped -= 1;
    }
    (out, clamped)
}

#[cfg(test)]
mod tests {
    use text_size::{TextRange, TextSize};

    use super::apply_text_edits;

    #[test]
    fn apply_text_edits_handles_multiple_edits_and_adjusts_cursor() {
        let source =
            "line0\n    sig unused\n    always {\n        unused = 0\n        out = 1\n    }\n";
        let sig_start = source.find("    sig unused\n").unwrap();
        let sig_end = sig_start + "    sig unused\n".len();
        let assign_start = source.find("        unused = 0\n").unwrap();
        let assign_end = assign_start + "        unused = 0\n".len();
        let out_pos = source.find("out = 1").unwrap();

        let edits = vec![
            (
                TextRange::new(
                    TextSize::from(sig_start as u32),
                    TextSize::from(sig_end as u32),
                ),
                String::new(),
            ),
            (
                TextRange::new(
                    TextSize::from(assign_start as u32),
                    TextSize::from(assign_end as u32),
                ),
                String::new(),
            ),
        ];

        let (updated, cursor) = apply_text_edits(source, &edits, out_pos);
        assert_eq!(updated, "line0\n    always {\n        out = 1\n    }\n");
        assert_eq!(&updated[cursor..cursor + 7], "out = 1");
    }
}
