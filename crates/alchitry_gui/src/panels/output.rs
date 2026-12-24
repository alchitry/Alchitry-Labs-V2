use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::{
    base::{
        TestSupportExt,
        input::{Escape, Replace, Search},
    },
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{
            Editor, EditorState, RopeExt, TextDecoration, TextDecorationCollection,
            default_context_menu,
        },
    },
    *,
};

use crate::{
    panels::editor::minimal_text_edit,
    services::settings::ScrollbarStyle,
    ui::{
        EditorSearchBar, Minimap, MinimapState, SmoothEditorScroll, SmoothScrollEditor,
        horizontal_only_scrollbar_renderer,
    },
    workspace::{SharedWorkspace, actions::ToggleBuildLogLineWrap},
};

pub(crate) struct OutputPanel {
    pub(crate) shared: SharedWorkspace,
    pub(crate) editor: Entity<EditorState>,
    pub(crate) search_bar: Entity<EditorSearchBar>,
    smooth_scroll: SmoothEditorScroll,
    minimap_state: Rc<RefCell<MinimapState>>,
    minimap_revision: u64,
    last_scrollbar_style: Option<ScrollbarStyle>,
    cached_char_advance: Option<(SharedString, Pixels, f64)>,
    empty_markers: Rc<Vec<(usize, Hsla)>>,
    decorations: TextDecorationCollection,
    last_decoration_colors: Option<(Hsla, Hsla)>,
    last_header_text: String,
    last_job_text: String,
    #[cfg(test)]
    render_count: std::cell::Cell<usize>,
}

impl OutputPanel {
    #[cfg(test)]
    pub(crate) fn render_count(&self) -> usize {
        self.render_count.get()
    }

    pub(crate) fn new(
        shared: SharedWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("text")
                .searchable(false)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(shared.build_log_line_wrap.get())
                .active_line_only_when_focused(true)
                .scroll_beyond_last_line(Some(0));
            state.set_readonly(true, cx);
            state
        });
        let search_bar = EditorSearchBar::new(&editor, window, cx);
        let decorations = editor.update(cx, |state, cx| {
            state.create_decorations_collection(Vec::new(), cx)
        });
        let smooth_scroll = SmoothEditorScroll::new(&editor);
        Self {
            shared,
            editor,
            search_bar,
            smooth_scroll,
            minimap_state: Rc::new(RefCell::new(MinimapState::default())),
            minimap_revision: 0,
            last_scrollbar_style: None,
            cached_char_advance: None,
            empty_markers: Rc::new(Vec::new()),
            decorations,
            last_decoration_colors: None,
            last_header_text: String::new(),
            last_job_text: String::new(),
            #[cfg(test)]
            render_count: std::cell::Cell::new(0),
        }
    }

    /// The build log only shows the output of the most recent job; live analysis
    /// diagnostics belong to the project summary.
    fn build_output_content(&self, cx: &App) -> (String, String, Vec<TextDecoration>) {
        let header_text = String::new();
        let mut decorations = Vec::new();
        let mut job_text = String::new();
        for (index, line) in self.shared.job_output.borrow().iter().enumerate() {
            if index > 0 {
                job_text.push('\n');
            }
            let start = job_text.len();
            job_text.push_str(line);
            if let Some(color) = log_line_color(line, cx) {
                decorations.push(TextDecoration::new(
                    start..job_text.len(),
                    HighlightStyle {
                        color: Some(color),
                        ..Default::default()
                    },
                ));
            }
        }
        (header_text, job_text, decorations)
    }

    fn synchronize_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let decoration_colors = (cx.theme().danger, cx.theme().warning);
        if self.last_header_text.is_empty()
            && self.last_decoration_colors == Some(decoration_colors)
            && job_output_matches_text(&self.shared.job_output.borrow(), &self.last_job_text)
        {
            return;
        }
        let (header_text, job_text, decorations) = self.build_output_content(cx);
        if header_text == self.last_header_text && job_text == self.last_job_text {
            if self.last_decoration_colors != Some(decoration_colors) {
                self.decorations.set(decorations, cx);
                self.last_decoration_colors = Some(decoration_colors);
            }
            return;
        }
        let full_text = format!("{header_text}{job_text}");
        if self.last_header_text.is_empty() && self.last_job_text.is_empty() {
            // An empty log is at its bottom, so a fresh build keeps tailing.
            self.editor.update(cx, |state, cx| {
                state.set_readonly(false, cx);
                state.set_value(full_text.clone(), window, cx);
                state.set_readonly(true, cx);
                let end = state.text().len();
                state.set_selected_range(end..end, cx);
                state.set_scroll_y_f64(-1_000_000_000.0, cx);
            });
            self.smooth_scroll.stop();
        } else {
            let old_header_len = self.last_header_text.len();
            let job_edit =
                minimal_text_edit(&self.last_job_text, &job_text).map(|(range, text)| {
                    (
                        (range.start + old_header_len)..(range.end + old_header_len),
                        text,
                    )
                });
            let header_edit = minimal_text_edit(&self.last_header_text, &header_text);
            let job_updated = job_text != self.last_job_text && !job_text.is_empty();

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

                if !(job_updated && !had_selection && was_at_bottom) {
                    state.set_selections(selections, cx);
                    let effective = self.smooth_scroll.effective_offset(point(
                        f64::from(f32::from(prev_scroll.x)),
                        prev_scroll_y,
                    ));
                    state.set_scroll_offset(
                        point(px(effective.x as f32), px(effective.y as f32)),
                        cx,
                    );
                    state.set_scroll_y_f64(effective.y, cx);
                } else {
                    let end = state.text().len();
                    state.set_selected_range(end..end, cx);
                    state.set_scroll_y_f64(-1_000_000_000.0, cx);
                    tailing_to_bottom = true;
                }
            });
            if tailing_to_bottom {
                self.smooth_scroll.stop();
            }
        }
        self.decorations.set(decorations, cx);
        self.last_decoration_colors = Some(decoration_colors);
        if self.last_job_text != job_text {
            self.minimap_revision = self.minimap_revision.wrapping_add(1);
        }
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
        "Build Log"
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
        #[cfg(test)]
        self.render_count.set(self.render_count.get() + 1);
        self.synchronize_output(window, cx);
        let menu_editor = self.editor.downgrade();
        let line_wrap = self.shared.build_log_line_wrap.clone();
        let scrollbar_style = self.shared.build_log_scrollbar.get();
        if self.last_scrollbar_style != Some(scrollbar_style) {
            self.last_scrollbar_style = Some(scrollbar_style);
            let scrollbar_renderer = (scrollbar_style == ScrollbarStyle::Minimap)
                .then(horizontal_only_scrollbar_renderer);
            self.editor.update(cx, |state, _| {
                state.set_scrollbar_renderer(scrollbar_renderer)
            });
        }
        let font_family = cx.theme().font_family.clone();
        let font_size = cx.theme().font_size;
        let (minimap, minimap_width) = if scrollbar_style == ScrollbarStyle::Minimap {
            let foreground = cx.theme().foreground;
            let last_job_text = &self.last_job_text;
            let source = self.minimap_state.borrow_mut().ensure_source(
                self.minimap_revision,
                foreground,
                || {
                    let mut spans = Vec::new();
                    let mut offset = 0;
                    for line in last_job_text.split('\n') {
                        if let Some(color) = log_line_color(line, cx) {
                            spans.push((offset..offset + line.len(), color));
                        }
                        offset += line.len() + 1;
                    }
                    (last_job_text.clone(), spans)
                },
            );
            let char_advance = match &self.cached_char_advance {
                Some((family, size, advance)) if *family == font_family && *size == font_size => {
                    *advance
                }
                _ => {
                    let text_system = window.text_system();
                    let font_id = text_system.resolve_font(&font(font_family.clone()));
                    let advance =
                        f64::from(f32::from(text_system.layout_width(font_id, font_size, '0')));
                    self.cached_char_advance = Some((font_family.clone(), font_size, advance));
                    advance
                }
            };
            let panel = cx.weak_entity();
            let on_hover_change = Rc::new(move |cx: &mut App| {
                let _ = panel.update(cx, |_, cx| cx.notify());
            });
            let minimap = Minimap::new(
                "build-log-minimap",
                &self.smooth_scroll,
                source,
                char_advance,
                self.empty_markers.clone(),
                cx.theme().background,
                cx.theme().muted.alpha(0.28),
                cx.theme().muted_foreground.alpha(0.25),
                cx.theme().muted_foreground.alpha(0.25),
                &self.minimap_state,
                on_hover_change,
            );
            (Some(minimap), Some(Minimap::element_width()))
        } else {
            (None, None)
        };
        let editor_view = SmoothScrollEditor::new(
            "smooth-scroll-output",
            &self.smooth_scroll,
            Editor::new(&self.editor)
                .aria_label("Build Log")
                .size_full()
                .bordered(false)
                .rounded_none()
                .readonly(true)
                .context_menu(move |menu, _, cx| {
                    let menu = match menu_editor.upgrade() {
                        Some(editor) => {
                            default_context_menu(menu, editor.read(cx).context_menu_capabilities())
                                .separator()
                        }
                        None => menu,
                    };
                    menu.menu_with_check(
                        "Wrap Lines",
                        line_wrap.get(),
                        Box::new(ToggleBuildLogLineWrap),
                    )
                }),
        );
        let mut output_row = div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(div().flex_1().h_full().child(editor_view));
        if let (Some(minimap), Some(width)) = (minimap, minimap_width) {
            output_row = output_row.child(
                div()
                    .id("build-log-minimap")
                    .test_support()
                    .w(width)
                    .flex_none()
                    .h_full()
                    .child(minimap),
            );
        }
        div()
            .id("output-region")
            .flex()
            .flex_col()
            .size_full()
            .font_family(font_family)
            .text_size(font_size)
            .test_support()
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                this.search_bar
                    .update(cx, |bar, cx| bar.open(false, window, cx));
            }))
            .on_action(cx.listener(|this, _: &Replace, window, cx| {
                this.search_bar
                    .update(cx, |bar, cx| bar.open(true, window, cx));
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                let closed = this
                    .search_bar
                    .update(cx, |bar, cx| bar.close(true, window, cx));
                if !closed {
                    cx.propagate();
                }
            }))
            .child(self.search_bar.clone())
            .child(output_row)
    }
}

fn job_output_matches_text(lines: &[String], text: &str) -> bool {
    if lines.is_empty() {
        return text.is_empty();
    }
    let expected_len: usize = lines.iter().map(String::len).sum::<usize>() + lines.len() - 1;
    if expected_len != text.len() {
        return false;
    }
    let bytes = text.as_bytes();
    let mut offset = 0;
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            if bytes.get(offset) != Some(&b'\n') {
                return false;
            }
            offset += 1;
        }
        let end = offset + line.len();
        if &bytes[offset..end] != line.as_bytes() {
            return false;
        }
        offset = end;
    }
    offset == bytes.len()
}

fn log_line_color(line: &str, cx: &App) -> Option<Hsla> {
    let trimmed = line.trim_start();
    if trimmed.starts_with("ERROR") || trimmed.starts_with("Job failed") {
        Some(cx.theme().danger)
    } else if trimmed.starts_with("CRITICAL WARNING") || trimmed.starts_with("WARNING") {
        Some(cx.theme().warning)
    } else {
        None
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

#[cfg(test)]
mod tests {
    use gpui_kit::{TestAppContext, component::ActiveTheme};

    use super::{adjust_selection_for_edit, job_output_matches_text, log_line_color};

    #[test]
    fn job_output_matches_text_checks_empty_single_and_multiline_logs() {
        assert!(job_output_matches_text(&[], ""));
        assert!(!job_output_matches_text(&[], "x"));
        assert!(!job_output_matches_text(&[String::new()], "x"));
        assert!(job_output_matches_text(&[String::new()], ""));
        assert!(job_output_matches_text(&["alpha".to_owned()], "alpha"));
        assert!(job_output_matches_text(
            &["alpha".to_owned(), "beta".to_owned(), String::new()],
            "alpha\nbeta\n"
        ));
        assert!(!job_output_matches_text(
            &["alpha".to_owned(), "beta".to_owned()],
            "alpha\ngamma"
        ));
        assert!(!job_output_matches_text(&["a\nb".to_owned()], "a\nb\n"));
    }

    #[test]
    fn adjust_selection_for_edit_shifts_clamps_and_collapses_across_edit_bounds() {
        // Selection entirely before edit stays unchanged.
        assert_eq!(adjust_selection_for_edit(1..4, &(5..8), 10, 30), 1..4);
        // Selection entirely after edit shifts by (inserted - removed).
        assert_eq!(adjust_selection_for_edit(10..15, &(2..5), 7, 30), 14..19);
        // Selection inside edit moves to end of inserted text.
        assert_eq!(adjust_selection_for_edit(4..6, &(2..8), 3, 20), 5..5);
        // Selection spanning edit keeps start and shifts end.
        assert_eq!(adjust_selection_for_edit(1..10, &(3..6), 1, 20), 1..8);
        // Clamps to new_len when text shrinks.
        assert_eq!(adjust_selection_for_edit(8..12, &(0..10), 2, 4), 2..4);
    }

    #[gpui_kit::test]
    fn log_line_color_classifies_errors_warnings_and_plain_lines(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::LabsTheme::dark().apply(cx);
            let danger = cx.theme().danger;
            let warning = cx.theme().warning;

            assert_eq!(log_line_color("ERROR: synthesis failed", cx), Some(danger));
            assert_eq!(log_line_color("  Job failed: exit 1", cx), Some(danger));
            assert_eq!(
                log_line_color("CRITICAL WARNING: timing slack", cx),
                Some(warning)
            );
            assert_eq!(log_line_color("  WARNING: unused net", cx), Some(warning));
            assert_eq!(log_line_color("INFO: writing bitstream", cx), None);
            assert_eq!(log_line_color("Normal output with ERROR inside", cx), None);
        });
    }
}
