use std::path::{Path, PathBuf};

use alchitry_diagnostics::FileId;
use alchitry_project::Language;
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder as _,
    *,
};
use text_size::TextSize;

use crate::{
    panels::EditorTabPanel, services::analysis::SymbolReference, ui::SmoothScrollExt,
    workspace::WorkspaceShell,
};

const REFERENCES_OVERLAY_CONTEXT: &str = "AlchitryReferencesOverlay";

pub(crate) struct ReferencesOverlayState {
    pub(crate) symbol_name: String,
    pub(crate) references: Vec<SymbolReference>,
    pub(crate) selected_index: usize,
    pub(crate) return_panel: WeakEntity<EditorTabPanel>,
}

fn supports_symbol_references(language: Language) -> bool {
    matches!(
        language,
        Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader | Language::Acf
    )
}

fn relative_display_path(project_root: Option<&Path>, path: &Path) -> String {
    if let Some(root) = project_root
        && let Ok(relative) = path.strip_prefix(root)
    {
        return relative.display().to_string();
    }
    let text = path.to_string_lossy();
    if let Some(component) = text.strip_prefix("alchitry-component:") {
        return component.to_owned();
    }
    text.into_owned()
}

struct ReferenceFileGroup<'a> {
    file: FileId,
    path: PathBuf,
    entries: Vec<(usize, &'a SymbolReference)>,
}

fn group_references_by_file(references: &[SymbolReference]) -> Vec<ReferenceFileGroup<'_>> {
    let mut groups: Vec<ReferenceFileGroup<'_>> = Vec::new();
    for (flat_idx, reference) in references.iter().enumerate() {
        if let Some(group) = groups.iter_mut().find(|group| group.file == reference.file) {
            group.entries.push((flat_idx, reference));
        } else {
            groups.push(ReferenceFileGroup {
                file: reference.file,
                path: reference.path.clone(),
                entries: vec![(flat_idx, reference)],
            });
        }
    }
    groups
}

fn editor_symbol_offset(panel: &Entity<EditorTabPanel>, cx: &App) -> usize {
    let state = panel.read(cx).editor.read(cx);
    let selected = state.selected_range();
    if !selected.is_empty() {
        selected.start
    } else {
        state.cursor()
    }
}

impl WorkspaceShell {
    pub(crate) fn dismiss_references_overlay(&mut self) {
        self.references_overlay = None;
    }

    pub(crate) fn find_references_at_cursor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.active_editor_panel(window, cx) else {
            *self.shared.status.borrow_mut() = "Open a file before finding references.".to_owned();
            cx.notify();
            return;
        };
        let offset = editor_symbol_offset(&panel, cx);
        self.find_references_at(panel, offset, window, cx);
    }

    pub(crate) fn find_references_at(
        &mut self,
        panel: Entity<EditorTabPanel>,
        offset: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        panel.update(cx, |panel, cx| {
            panel.dismiss_rename_symbol(None, cx);
        });
        let file = panel.read(cx).file;
        let Some(document) = self.shared.documents.borrow().get(file).cloned() else {
            return;
        };
        if !supports_symbol_references(document.language) {
            *self.shared.status.borrow_mut() =
                "Find References is not available for this file type.".to_owned();
            cx.notify();
            return;
        }
        let clamped_offset = offset.min(document.text.len());
        let revision = document.revision;
        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session.analysis.references(
                file,
                TextSize::from(clamped_offset.min(u32::MAX as usize) as u32),
                revision,
            )
        };
        let expected_generation = self.shared.generation.get();
        let return_panel = panel.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(result)) = receiver.recv().await else {
                return;
            };
            let _ = this.update_in(cx, |shell, window, cx| {
                if shell.shared.generation.get() != expected_generation {
                    return;
                }
                let current_revision = shell
                    .shared
                    .documents
                    .borrow()
                    .get(file)
                    .map(|doc| doc.revision);
                if current_revision != Some(revision) {
                    return;
                }
                let Some(result) = result else {
                    *shell.shared.status.borrow_mut() = "No references found at cursor.".to_owned();
                    cx.notify();
                    return;
                };
                if result.references.is_empty() {
                    *shell.shared.status.borrow_mut() = "No references found at cursor.".to_owned();
                    cx.notify();
                    return;
                }
                let selected_index = result
                    .references
                    .iter()
                    .position(|reference| {
                        reference.file == file
                            && usize::from(reference.range.start()) <= clamped_offset
                            && clamped_offset <= usize::from(reference.range.end())
                    })
                    .unwrap_or(0);
                let ref_count = result.references.len();
                let symbol = result.symbol_name.clone();
                shell.references_overlay = Some(ReferencesOverlayState {
                    symbol_name: result.symbol_name,
                    references: result.references,
                    selected_index,
                    return_panel,
                });
                shell.references_scroll.reset_to_origin();
                shell.references_focus.focus(window, cx);
                *shell.shared.status.borrow_mut() = format!(
                    "Found {ref_count} reference{} for `{symbol}`.",
                    if ref_count == 1 { "" } else { "s" }
                );
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn close_references_overlay(
        &mut self,
        refocus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.references_overlay.take() else {
            return;
        };
        if refocus_editor
            && let Some(panel) = state
                .return_panel
                .upgrade()
                .or_else(|| self.active_editor_panel(window, cx))
        {
            panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn move_reference_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(state) = self.references_overlay.as_mut() else {
            return;
        };
        if state.references.is_empty() {
            return;
        }
        let len = state.references.len() as isize;
        state.selected_index = (state.selected_index as isize + delta).rem_euclid(len) as usize;
        cx.notify();
    }

    pub(crate) fn jump_to_reference(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reference = self
            .references_overlay
            .as_ref()
            .and_then(|state| state.references.get(index).cloned());
        let Some(reference) = reference else {
            return;
        };
        self.references_overlay = None;
        if let Some(panel) = self.open_file(reference.file, window, cx) {
            let editor = panel.read(cx).editor.clone();
            editor.update(cx, |state, cx| {
                let len = state.text().len();
                let mut start = usize::from(reference.range.start()).min(len);
                while start > 0 && !state.text().is_char_boundary(start) {
                    start -= 1;
                }
                let mut end = usize::from(reference.range.end()).min(len).max(start);
                while end < len && !state.text().is_char_boundary(end) {
                    end += 1;
                }
                state.set_selected_range(start..end, cx);
            });
            panel.update(cx, |panel, cx| {
                panel.refresh_symbol_highlights(cx);
            });
            panel.read(cx).editor.focus_handle(cx).focus(window, cx);
        }
        let file_label = reference
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file");
        *self.shared.status.borrow_mut() = format!("Jumped to {file_label}:{}", reference.line);
        cx.notify();
    }

    pub(in crate::workspace) fn render_references_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.references_overlay.as_ref()?;
        let theme = cx.theme();
        let project_root = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.path.parent().map(Path::to_path_buf));
        let groups = group_references_by_file(&state.references);
        let file_count = groups.len();
        let ref_count = state.references.len();
        let viewport = window.viewport_size();
        let overlay_width = (viewport.width - px(48.)).min(px(680.)).max(px(320.));
        let max_list_height = (viewport.height - px(180.)).min(px(360.)).max(px(140.));

        let mut list = div().flex().flex_col().gap_1().p_2();
        let hover_bg = theme.muted;
        let selected_bg = theme.accent;
        let decl_bg = theme.warning.alpha(0.18);
        let decl_fg = theme.warning;
        let match_bg = theme.info.alpha(0.22);

        for (group_idx, group) in groups.into_iter().enumerate() {
            let rel_path = relative_display_path(project_root.as_deref(), &group.path);
            let entries = group.entries;
            let entry_count = entries.len();
            list = list.child(
                div()
                    .id(("references-file-group", group_idx))
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .mt(if group_idx == 0 { px(0.) } else { px(4.) })
                    .rounded_sm()
                    .bg(theme.muted.alpha(0.45))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .child(
                                Icon::new(IconName::File)
                                    .xsmall()
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .truncate()
                                    .child(rel_path),
                            ),
                    )
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.background.alpha(0.6))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(entry_count.to_string()),
                    ),
            );

            for (flat_idx, reference) in entries {
                let is_selected = flat_idx == state.selected_index;
                let snippet = &reference.snippet;
                let hl = &reference.snippet_highlight;
                let before = snippet.get(..hl.start).unwrap_or_default().to_owned();
                let matched = snippet.get(hl.clone()).unwrap_or_default().to_owned();
                let after = snippet.get(hl.end..).unwrap_or_default().to_owned();
                let location_label = format!("{}:{}", reference.line, reference.column);

                let row = div()
                    .id(("reference-item", flat_idx))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if is_selected {
                        selected_bg
                    } else {
                        theme.transparent
                    })
                    .hover(move |row| row.bg(if is_selected { selected_bg } else { hover_bg }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.jump_to_reference(flat_idx, window, cx);
                    }))
                    .child(
                        div()
                            .w(px(54.))
                            .flex_none()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(location_label),
                    )
                    .when(reference.decl, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .bg(decl_bg)
                                .text_color(decl_fg)
                                .text_xs()
                                .font_semibold()
                                .child("decl"),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.foreground)
                            .whitespace_nowrap()
                            .when(!before.is_empty(), |this| this.child(before))
                            .when(!matched.is_empty(), |this| {
                                this.child(
                                    div()
                                        .px_0p5()
                                        .rounded_sm()
                                        .bg(match_bg)
                                        .font_semibold()
                                        .child(matched),
                                )
                            })
                            .when(!after.is_empty(), |this| this.child(after)),
                    );
                list = list.child(row);
            }
        }

        let summary = format!(
            "{ref_count} reference{} in {file_count} file{}",
            if ref_count == 1 { "" } else { "s" },
            if file_count == 1 { "" } else { "s" },
        );
        let left_offset = ((viewport.width - overlay_width) * 0.5).max(px(24.));
        let anchor_bounds = Bounds::new(point(left_offset, px(56.)), size(px(0.), px(0.)));

        let card = div()
            .id("references-overlay")
            .test_support()
            .occlude()
            .track_focus(&self.references_focus)
            .key_context(REFERENCES_OVERLAY_CONTEXT)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        this.close_references_overlay(true, window, cx);
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.move_reference_selection(-1, cx);
                    }
                    "down" => {
                        cx.stop_propagation();
                        this.move_reference_selection(1, cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        if let Some(index) = this
                            .references_overlay
                            .as_ref()
                            .map(|state| state.selected_index)
                        {
                            this.jump_to_reference(index, window, cx);
                        }
                    }
                    _ => {}
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                this.close_references_overlay(false, window, cx);
            }))
            .w(overlay_width)
            .flex()
            .flex_col()
            .overflow_hidden()
            .font_family(theme.font_family.clone())
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow_lg()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .id("references-title")
                            .test_support()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(div().text_sm().font_semibold().child("References"))
                            .child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.muted)
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .font_semibold()
                                    .child(state.symbol_name.clone()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(summary),
                            ),
                    )
                    .child(
                        Button::new("references-close")
                            .ghost()
                            .size_6()
                            .p_0()
                            .icon(IconName::Close)
                            .tooltip("Close (Esc)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.close_references_overlay(true, window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("references-list")
                    .max_h(max_list_height)
                    .overflow_y_scroll()
                    .restrict_scroll_to_axis()
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .child(list)
                    .smooth_scroll(&self.references_scroll),
            )
            .child(
                div()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("↑↓ Navigate · Enter Jump · Esc Close"),
            );

        Some(
            deferred(
                anchored()
                    .attach(anchor_bounds, Anchor::TopLeft)
                    .anchor(Anchor::TopLeft)
                    .child(card),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }
}
