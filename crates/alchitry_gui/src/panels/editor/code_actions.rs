//! Quick Fix & Code Actions controller and overlay rendering for `EditorTabPanel`.
use std::{collections::BTreeMap, ops::Range};

use alchitry_diagnostics::FileId;
use alchitry_project::WorkspaceCodeAction;
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        input::{CodeActionProvider, RopeExt as _},
    },
    component::{ActiveTheme, input::EditorState},
    *,
};
use lsp_types::CodeAction;
use text_size::{TextRange, TextSize};

use crate::ui::{CodeActionRow, CodeActionsPopover};

use super::EditorTabPanel;

#[derive(Clone, Debug)]
pub(crate) struct CodeActionsMenu {
    pub(crate) anchor_range: Range<usize>,
    pub(crate) actions: Vec<WorkspaceCodeAction>,
    pub(crate) selected_index: usize,
    pub(crate) revision: u64,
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

    #[cfg(test)]
    pub(crate) fn line_code_actions(&self) -> &[WorkspaceCodeAction] {
        &self.line_code_actions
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
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session
                .analysis
                .code_actions_in_range(self.file, text_range, document.revision)
        };
        let expected_revision = document.revision;
        let expected_generation = self.shared.generation.get();
        let file = self.file;
        let anchor_range = start..end;
        let shared = self.shared.clone();
        let panel = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let actions = match receiver.recv().await {
                    Ok(Ok(actions)) => actions,
                    _ => return,
                };
                let _ = cx.update(|window, cx| {
                    if shared.generation.get() != expected_generation {
                        return;
                    }
                    let current_revision =
                        shared.documents.borrow().get(file).map(|doc| doc.revision);
                    if current_revision != Some(expected_revision) {
                        return;
                    }
                    let _ = panel.update(cx, |panel, cx| {
                        panel.present_code_actions(
                            anchor_range,
                            actions,
                            expected_revision,
                            window,
                            cx,
                        );
                    });
                });
            })
            .detach();
    }

    fn present_code_actions(
        &mut self,
        anchor_range: Range<usize>,
        actions: Vec<WorkspaceCodeAction>,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_symbol_hover(cx);
        if actions.is_empty() {
            self.code_actions_menu = None;
            *self.shared.status.borrow_mut() =
                "No quick fixes or code actions available.".to_owned();
            cx.notify();
            return;
        }
        self.code_actions_menu = Some(CodeActionsMenu {
            anchor_range,
            actions,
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
        let len = menu.actions.len();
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
            && index < menu.actions.len()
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
        if let Some(action) = menu.actions.into_iter().nth(index) {
            self.apply_code_action(action, window, cx);
        } else {
            let focus_handle = self.editor.focus_handle(cx);
            window.focus(&focus_handle, cx);
            cx.notify();
        }
    }

    pub(crate) fn apply_code_action(
        &mut self,
        action: WorkspaceCodeAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.code_actions_menu = None;
        self.dismiss_symbol_hover(cx);

        let mut edits_by_file: BTreeMap<FileId, Vec<(TextRange, String)>> = BTreeMap::new();
        for (file, range, replacement) in action.edits {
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
                if new_text != old_text {
                    self.editor.update(cx, |state, cx| {
                        state.replace_all(new_text.clone(), window, cx);
                        state.set_selected_range(new_cursor..new_cursor, cx);
                        let new_line = state.text().offset_to_position(new_cursor).line as f64;
                        state.set_scroll_y_f64(
                            old_scroll_y - (new_line - old_line as f64) * line_height,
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
                            new_text,
                            updated_doc.role,
                            updated_doc.revision,
                        );
                    }
                    let shell = self.shell.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.sync_document_views(file, window, cx);
                            shell.schedule_autosave(window, cx);
                        });
                    });
                }
            }
        }

        let focus_handle = self.editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        *self.shared.status.borrow_mut() = format!("Applied: {}", action.title);
        self.line_code_actions.clear();
        self.last_line_actions_state = None;
        let shell = self.shell.clone();
        window.defer(cx, move |_, cx| {
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
        cx.notify();
    }

    pub(crate) fn refresh_line_code_actions(&mut self, cx: &mut Context<Self>) {
        let Some((revision, read_only, is_lucid)) =
            self.shared.documents.borrow().get(self.file).map(|doc| {
                (
                    doc.revision,
                    doc.read_only,
                    doc.language == alchitry_project::Language::Lucid,
                )
            })
        else {
            return;
        };
        if read_only || !is_lucid {
            if !self.line_code_actions.is_empty() {
                self.line_code_actions.clear();
                cx.notify();
            }
            return;
        }
        let cursor = self.editor.read(cx).cursor();
        let line = self.editor.read(cx).text().offset_to_position(cursor).line as usize;
        let diag_count = self
            .shared
            .diagnostics
            .borrow()
            .iter()
            .filter(|d| d.file == self.file)
            .count();
        let state_key = (line, revision, diag_count);
        if self.last_line_actions_state == Some(state_key) {
            return;
        }
        self.last_line_actions_state = Some(state_key);

        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session.analysis.code_actions(
                self.file,
                TextSize::from(cursor.min(u32::MAX as usize) as u32),
                revision,
            )
        };
        let expected_generation = self.shared.generation.get();
        let shared = self.shared.clone();
        let file = self.file;
        let panel = cx.entity().downgrade();
        self._line_actions_task = Some(cx.spawn(async move |_, cx| {
            let actions = match receiver.recv().await {
                Ok(Ok(actions)) => actions,
                _ => return,
            };
            cx.update(|cx| {
                if shared.generation.get() != expected_generation {
                    return;
                }
                let current_revision = shared.documents.borrow().get(file).map(|doc| doc.revision);
                if current_revision != Some(revision) {
                    return;
                }
                let _ = panel.update(cx, |panel, cx| {
                    if panel.last_line_actions_state == Some(state_key)
                        && panel.line_code_actions != actions
                    {
                        panel.line_code_actions = actions;
                        cx.notify();
                    }
                });
            });
        }));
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
            .actions
            .iter()
            .map(|action| CodeActionRow {
                title: action.title.clone().into(),
                kind: action.kind,
                is_preferred: action.is_preferred,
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

    pub(crate) fn render_code_actions_lightbulb(
        &self,
        read_only: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if read_only || self.code_actions_menu.is_some() || self.line_code_actions.is_empty() {
            return None;
        }
        let state = self.editor.read(cx);
        let row = state.text().offset_to_position(state.cursor()).line as usize;
        let row_bounds = state.row_bounds(row)?;
        let input_bounds = state.input_bounds();
        if row_bounds.bottom() <= input_bounds.top() || row_bounds.top() >= input_bounds.bottom() {
            return None;
        }
        let theme = cx.theme();
        let panel = cx.entity().downgrade();
        let lightbulb = div()
            .id("code-actions-lightbulb")
            .test_support()
            .occlude()
            .ml(px(2.))
            .w(px(16.))
            .h(row_bounds.size.height.min(px(20.)))
            .flex()
            .items_center()
            .justify_center()
            .rounded_sm()
            .cursor_pointer()
            .bg(theme.warning.alpha(0.16))
            .text_color(theme.warning)
            .hover(|style| style.bg(theme.warning.alpha(0.28)))
            .text_xs()
            .font_semibold()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                let _ = panel.update(cx, |panel, cx| {
                    panel.open_code_actions(window, cx);
                });
            })
            .child("✦");

        Some(
            deferred(
                anchored()
                    .attach(row_bounds, Anchor::TopLeft)
                    .anchor(Anchor::TopLeft)
                    .child(lightbulb),
            )
            .with_priority(1)
            .into_any_element(),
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
