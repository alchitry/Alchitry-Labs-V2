//! Inline Rename Symbol controller and popover rendering for `EditorTabPanel`.
use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::FileId;
use alchitry_project::RenameTarget;
use gpui_kit::{base::input::RopeExt as _, *};
use text_size::TextSize;

use crate::ui::RenameSymbolPopover;

use super::EditorTabPanel;

#[derive(Clone, Debug)]
pub(crate) struct RenameSymbolSession {
    pub(crate) target: RenameTarget,
    pub(crate) revision: u64,
    pub(crate) error: Option<String>,
}

impl EditorTabPanel {
    #[cfg(test)]
    pub(crate) fn rename_session(&self) -> Option<&RenameSymbolSession> {
        self.rename_symbol.as_ref()
    }

    pub(crate) fn open_rename_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let offset = self.editor.read(cx).cursor();
        self.open_rename_symbol_at(offset, window, cx);
    }

    pub(crate) fn open_rename_symbol_at(
        &mut self,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.shared.documents.borrow().get(self.file).cloned() else {
            return;
        };
        if document.read_only {
            *self.shared.status.borrow_mut() =
                "Symbols in read-only files cannot be renamed.".to_owned();
            cx.notify();
            return;
        }
        let clamped = offset.min(document.text.len());
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session.analysis.prepare_rename(
                self.file,
                TextSize::from(clamped.min(u32::MAX as usize) as u32),
                document.revision,
            )
        };
        let expected_revision = document.revision;
        let expected_generation = self.shared.generation.get();
        let file = self.file;
        let shared = self.shared.clone();
        let panel = cx.entity().downgrade();
        self._rename_task = Some(window.spawn(cx, async move |cx| {
            let result = match receiver.recv().await {
                Ok(result) => result,
                Err(_) => return,
            };
            let _ = cx.update(|window, cx| {
                if shared.generation.get() != expected_generation {
                    return;
                }
                let current_revision = shared.documents.borrow().get(file).map(|doc| doc.revision);
                if current_revision != Some(expected_revision) {
                    return;
                }
                let _ = panel.update(cx, |panel, cx| match result {
                    Ok(target) => {
                        panel.present_rename_symbol(target, expected_revision, window, cx);
                    }
                    Err(message) => {
                        *panel.shared.status.borrow_mut() = format!("Cannot rename: {message}");
                        cx.notify();
                    }
                });
            });
        }));
    }

    pub(crate) fn present_rename_symbol(
        &mut self,
        target: RenameTarget,
        revision: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_symbol_hover(cx);
        self.dismiss_code_actions(None, cx);
        let current_name = target.current_name.clone();
        self.rename_symbol = Some(RenameSymbolSession {
            target,
            revision,
            error: None,
        });
        self.rename_input.update(cx, |input, cx| {
            input.set_value(current_name, window, cx);
            input.select_all(window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn dismiss_rename_symbol(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self._rename_task = None;
        if self.rename_symbol.take().is_some() {
            if let Some(window) = window {
                let focus_handle = self.editor.focus_handle(cx);
                window.focus(&focus_handle, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn submit_rename_symbol(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session_state) = self.rename_symbol.clone() else {
            return;
        };
        let new_name = self.rename_input.read(cx).value().trim().to_owned();
        if new_name.is_empty() {
            if let Some(active) = self.rename_symbol.as_mut() {
                active.error = Some("Enter a new identifier name.".to_owned());
                cx.notify();
            }
            return;
        }
        if new_name == session_state.target.current_name {
            self.dismiss_rename_symbol(Some(window), cx);
            return;
        }
        let expected_revisions: HashMap<FileId, u64> = self
            .shared
            .documents
            .borrow()
            .iter()
            .map(|doc| (doc.id, doc.revision))
            .collect();
        if expected_revisions.get(&self.file).copied() != Some(session_state.revision) {
            self.dismiss_rename_symbol(Some(window), cx);
            return;
        }

        let offset = session_state.target.range.start();
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session
                .analysis
                .rename(self.file, offset, new_name.clone(), session_state.revision)
        };
        let expected_generation = self.shared.generation.get();
        let expected_revision = session_state.revision;
        let old_name = session_state.target.current_name.clone();
        let file = self.file;
        let shared = self.shared.clone();
        let panel = cx.entity().downgrade();
        self._rename_task = Some(window.spawn(cx, async move |cx| {
            let result = match receiver.recv().await {
                Ok(result) => result,
                Err(_) => return,
            };
            let _ = cx.update(|window, cx| {
                if shared.generation.get() != expected_generation {
                    return;
                }
                {
                    let documents = shared.documents.borrow();
                    if documents.get(file).map(|doc| doc.revision) != Some(expected_revision) {
                        return;
                    }
                    if let Ok(edits) = &result {
                        let all_fresh = edits.iter().all(|(edit_file, _, _)| {
                            expected_revisions.get(edit_file).copied()
                                == documents.get(*edit_file).map(|doc| doc.revision)
                        });
                        if !all_fresh {
                            return;
                        }
                    }
                }
                let _ = panel.update(cx, |panel, cx| {
                    if panel.rename_symbol.is_none() {
                        return;
                    }
                    match result {
                        Ok(edits) => {
                            let edit_count = edits.len();
                            let file_count = edits
                                .iter()
                                .map(|(edit_file, _, _)| *edit_file)
                                .collect::<HashSet<_>>()
                                .len();
                            let status = if file_count > 1 {
                                format!(
                                    "Renamed '{old_name}' to '{new_name}' ({edit_count} uses across {file_count} files)"
                                )
                            } else {
                                format!(
                                    "Renamed '{old_name}' to '{new_name}' ({edit_count} {})",
                                    if edit_count == 1 { "use" } else { "uses" }
                                )
                            };
                            panel.rename_symbol = None;
                            panel.apply_workspace_edits(edits, status, window, cx);
                        }
                        Err(error) => {
                            if let Some(active) = panel.rename_symbol.as_mut() {
                                active.error = Some(error);
                                cx.notify();
                            }
                        }
                    }
                });
            });
        }));
    }

    pub(crate) fn render_rename_popover(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let session = self.rename_symbol.as_ref()?;
        let state = self.editor.read(cx);
        let text_len = state.text().len();
        let start = usize::from(session.target.range.start()).min(text_len);
        let end = usize::from(session.target.range.end())
            .min(text_len)
            .max((start + 1).min(text_len));
        let trigger = state.range_to_bounds(&(start..end)).or_else(|| {
            let row = state.text().offset_to_position(start).line as usize;
            state.row_bounds(row)
        })?;
        let summary = if session.target.file_count > 1 {
            format!(
                "{} uses · {} files",
                session.target.occurrence_count, session.target.file_count
            )
        } else if session.target.occurrence_count == 1 {
            "1 use".to_owned()
        } else {
            format!("{} uses", session.target.occurrence_count)
        };
        let panel_submit = cx.entity().downgrade();
        let panel_dismiss = cx.entity().downgrade();
        Some(
            RenameSymbolPopover::new(
                trigger,
                self.rename_input.clone(),
                session.target.kind_label,
                summary,
                session.error.clone().map(Into::into),
                move |window, cx| {
                    let _ = panel_submit.update(cx, |panel, cx| {
                        panel.submit_rename_symbol(window, cx);
                    });
                },
                move |window, cx| {
                    let _ = panel_dismiss.update(cx, |panel, cx| {
                        panel.dismiss_rename_symbol(Some(window), cx);
                    });
                },
            )
            .render(window, cx),
        )
    }
}
