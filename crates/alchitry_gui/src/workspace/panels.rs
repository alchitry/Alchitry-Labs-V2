use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{Editor, EditorState, RopeExt, TextDecoration, TextDecorationCollection},
    },
    *,
};

use super::{SharedWorkspace, SmoothScrollEditor, SmoothScrollState, editor::minimal_text_edit};

pub(crate) struct ProjectSummaryPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
}

impl EventEmitter<PanelEvent> for ProjectSummaryPanel {}

impl Focusable for ProjectSummaryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectSummaryPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectSummaryPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProjectSummaryPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project Summary"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for ProjectSummaryPanel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return div()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .text_sm()
                .child("Open or create a project to see its summary.");
        };
        let board = session
            .info
            .board
            .map(|board| board.name())
            .unwrap_or("Unknown");
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_6()
            .child(
                div()
                    .text_xl()
                    .font_semibold()
                    .child(session.info.name.clone()),
            )
            .child(format!("Board: {board}"))
            .child(format!(
                "Top module: {}",
                session.info.top.as_deref().unwrap_or("Not selected")
            ))
            .child(format!("{} project files", session.info.files.len()))
            .child(format!("{} live diagnostics", session.diagnostic_count))
    }
}

pub(crate) struct OutputPanel {
    pub(super) shared: SharedWorkspace,
    pub(crate) editor: Entity<EditorState>,
    smooth_scroll: Rc<RefCell<SmoothScrollState>>,
    decorations: TextDecorationCollection,
    last_header_text: String,
    last_job_text: String,
}

impl OutputPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("text")
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .active_line_only_when_focused(true)
                .scroll_beyond_last_line(Some(0))
        });
        let decorations = editor.update(cx, |state, cx| {
            state.create_decorations_collection(Vec::new(), cx)
        });
        Self {
            shared,
            editor,
            smooth_scroll: Rc::new(RefCell::new(SmoothScrollState::default())),
            decorations,
            last_header_text: String::new(),
            last_job_text: String::new(),
        }
    }

    fn build_output_content(&self, cx: &App) -> (String, String, Vec<TextDecoration>) {
        let mut header_text = self.shared.status.borrow().clone();
        let mut decorations = Vec::new();
        if let Some(session) = self.shared.session.borrow().as_ref() {
            for diagnostic in session.analysis.diagnostics() {
                header_text.push('\n');
                let start = header_text.len();
                let line = format!("{}: {}", diagnostic.severity.as_str(), diagnostic.message);
                header_text.push_str(&line);
                let end = header_text.len();
                let color = match diagnostic.severity {
                    alchitry_diagnostics::Severity::Error => cx.theme().danger,
                    alchitry_diagnostics::Severity::Warning => cx.theme().warning,
                    alchitry_diagnostics::Severity::Info => cx.theme().info,
                };
                decorations.push(TextDecoration::new(
                    start..end,
                    HighlightStyle {
                        color: Some(color),
                        ..Default::default()
                    },
                ));
            }
        }
        let mut job_text = String::new();
        for line in self.shared.job_output.borrow().iter() {
            job_text.push('\n');
            job_text.push_str(line);
        }
        (header_text, job_text, decorations)
    }

    fn synchronize_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (header_text, job_text, decorations) = self.build_output_content(cx);
        if header_text == self.last_header_text && job_text == self.last_job_text {
            return;
        }
        let full_text = format!("{header_text}{job_text}");
        if self.last_header_text.is_empty() && self.last_job_text.is_empty() {
            self.editor.update(cx, |state, cx| {
                state.set_value(full_text.clone(), window, cx);
            });
        } else {
            let old_header_len = self.last_header_text.len();
            let old_total_len = old_header_len + self.last_job_text.len();
            let job_edit =
                minimal_text_edit(&self.last_job_text, &job_text).map(|(range, text)| {
                    (
                        (range.start + old_header_len)..(range.end + old_header_len),
                        text,
                    )
                });
            let header_edit = minimal_text_edit(&self.last_header_text, &header_text);
            let is_pure_append = header_edit.is_none()
                && job_edit.as_ref().is_some_and(|(range, replacement)| {
                    range.start == old_total_len && range.is_empty() && !replacement.is_empty()
                });

            let mut tailing_to_bottom = false;
            self.editor.update(cx, |state, cx| {
                let prev_scroll = state.scroll_offset();
                let prev_scroll_y = state.scroll_y_f64();
                let viewport_height = f64::from(f32::from(state.input_bounds().size.height));
                let content_height = state.content_height_f64();
                let was_at_bottom = content_height <= viewport_height
                    || (-prev_scroll_y + viewport_height + 4.0) >= content_height;
                let mut selections = state.selections();
                let had_selection = selections
                    .iter()
                    .any(|(selection, _)| !selection.is_empty());

                state.set_readonly(false, cx);
                // Apply the trailing job-output edit before the header edit so header offsets stay valid.
                if let Some((range, replacement)) = &job_edit {
                    let rope = state.text().clone();
                    let range_utf16 = rope.offset_to_offset_utf16(range.start)
                        ..rope.offset_to_offset_utf16(range.end);
                    EntityInputHandler::replace_text_in_range(
                        state,
                        Some(range_utf16),
                        replacement,
                        window,
                        cx,
                    );
                    let new_len = state.text().len();
                    for (selection, _) in &mut selections {
                        *selection = adjust_selection_for_edit(
                            selection.clone(),
                            range,
                            replacement.len(),
                            new_len,
                        );
                    }
                }
                if let Some((range, replacement)) = &header_edit {
                    let rope = state.text().clone();
                    let range_utf16 = rope.offset_to_offset_utf16(range.start)
                        ..rope.offset_to_offset_utf16(range.end);
                    EntityInputHandler::replace_text_in_range(
                        state,
                        Some(range_utf16),
                        replacement,
                        window,
                        cx,
                    );
                    let new_len = state.text().len();
                    for (selection, _) in &mut selections {
                        *selection = adjust_selection_for_edit(
                            selection.clone(),
                            range,
                            replacement.len(),
                            new_len,
                        );
                    }
                }
                state.set_readonly(true, cx);

                if !(is_pure_append && !had_selection && was_at_bottom) {
                    state.set_selections(selections, cx);
                    let smooth = self.smooth_scroll.borrow();
                    if smooth.is_animating() {
                        let (scroll_x, scroll_y) = smooth.last_applied_offset();
                        state
                            .set_scroll_offset(point(px(scroll_x as f32), px(scroll_y as f32)), cx);
                        state.set_scroll_y_f64(scroll_y, cx);
                    } else {
                        state.set_scroll_offset(prev_scroll, cx);
                        state.set_scroll_y_f64(prev_scroll_y, cx);
                    }
                } else {
                    tailing_to_bottom = true;
                }
            });
            if tailing_to_bottom {
                self.smooth_scroll.borrow_mut().reset();
            }
        }
        self.decorations.set(decorations, cx);
        self.last_header_text = header_text;
        self.last_job_text = job_text;
    }
}

impl EventEmitter<PanelEvent> for OutputPanel {}

impl Focusable for OutputPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl BasePanel for OutputPanel {
    fn panel_name(&self) -> &'static str {
        "OutputPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for OutputPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Output"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for OutputPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.synchronize_output(window, cx);
        div()
            .id("output-region")
            .size_full()
            .font_family("JetBrains Mono")
            .text_size(px(13.))
            .test_support()
            .child(SmoothScrollEditor::new(
                "smooth-scroll-output",
                &self.editor,
                &self.smooth_scroll,
                Editor::new(&self.editor)
                    .aria_label("Output")
                    .size_full()
                    .readonly(true),
            ))
    }
}

fn adjust_selection_for_edit(
    range: Range<usize>,
    edit_range: &Range<usize>,
    inserted_len: usize,
    new_len: usize,
) -> Range<usize> {
    let shift = |offset: usize| -> usize {
        if offset <= edit_range.start {
            offset
        } else if offset >= edit_range.end {
            (offset + inserted_len).saturating_sub(edit_range.len())
        } else {
            edit_range.start + inserted_len
        }
    };
    let start = shift(range.start).min(new_len);
    let end = shift(range.end).clamp(start, new_len);
    start..end
}
