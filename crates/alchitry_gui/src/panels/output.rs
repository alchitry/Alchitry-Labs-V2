use std::{cell::RefCell, ops::Range, path::Path, rc::Rc, sync::LazyLock, time::Duration};

use alchitry_diagnostics::FileId;
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        input::{Escape, Replace, Search},
    },
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{
            Editor, EditorState, RopeExt, TextDecoration, TextDecorationCollection,
            default_context_menu,
        },
    },
    prelude::FluentBuilder as _,
    *,
};
use regex::Regex;

use crate::{
    panels::editor::minimal_text_edit,
    services::settings::ScrollbarStyle,
    ui::{
        EditorSearchBar, LabsButtonExt, Minimap, MinimapSource, MinimapState, MultiSliderOption,
        SmoothEditorScroll, SmoothScrollEditor, ghost_button, horizontal_only_scrollbar_renderer,
        multi_slider,
    },
    workspace::{BuildState, SharedWorkspace, WorkspaceShell, actions::ToggleBuildLogLineWrap},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LogSeverityFilter {
    #[default]
    All,
    WarningsAndErrors,
    Errors,
}

impl LogSeverityFilter {
    pub(crate) fn matches(self, severity: LogLineSeverity) -> bool {
        match self {
            Self::All => true,
            Self::WarningsAndErrors => {
                matches!(severity, LogLineSeverity::Warning | LogLineSeverity::Error)
            }
            Self::Errors => matches!(severity, LogLineSeverity::Error),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LogLineSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum BuildStage {
    Translate,
    Synthesize,
    PlaceAndRoute,
    Bitstream,
}

impl BuildStage {
    const ALL: [Self; 4] = [
        Self::Translate,
        Self::Synthesize,
        Self::PlaceAndRoute,
        Self::Bitstream,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Translate => "Translate",
            Self::Synthesize => "Synthesize",
            Self::PlaceAndRoute => "Place & Route",
            Self::Bitstream => "Bitstream",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuildStageOutcome {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BuildStageProgress {
    pub(crate) stage: BuildStage,
    pub(crate) outcome: BuildStageOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StageStepState {
    Pending,
    Active,
    Completed,
    Failed,
    Cancelled,
}

impl BuildStageProgress {
    fn step_state(self, step: BuildStage) -> StageStepState {
        match self.outcome {
            BuildStageOutcome::Succeeded => StageStepState::Completed,
            BuildStageOutcome::Running => {
                if step < self.stage {
                    StageStepState::Completed
                } else if step == self.stage {
                    StageStepState::Active
                } else {
                    StageStepState::Pending
                }
            }
            BuildStageOutcome::Failed => {
                if step < self.stage {
                    StageStepState::Completed
                } else if step == self.stage {
                    StageStepState::Failed
                } else {
                    StageStepState::Pending
                }
            }
            BuildStageOutcome::Cancelled => {
                if step < self.stage {
                    StageStepState::Completed
                } else if step == self.stage {
                    StageStepState::Cancelled
                } else {
                    StageStepState::Pending
                }
            }
        }
    }

    pub(crate) fn aria_label(self) -> String {
        let status = match self.outcome {
            BuildStageOutcome::Running => "running",
            BuildStageOutcome::Succeeded => "succeeded",
            BuildStageOutcome::Failed => "failed",
            BuildStageOutcome::Cancelled => "cancelled",
        };
        format!("Build stage: {} ({status})", self.stage.label())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedFileRef {
    pub(crate) range: Range<usize>,
    pub(crate) path: String,
    pub(crate) line: u32,
    pub(crate) col: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LogFileLink {
    pub(crate) range: Range<usize>,
    pub(crate) line_range: Range<usize>,
    pub(crate) file: FileId,
    pub(crate) line: u32,
    pub(crate) col: Option<u32>,
}

pub(crate) struct OutputPanel {
    pub(crate) shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    pub(crate) editor: Entity<EditorState>,
    pub(crate) search_bar: Entity<EditorSearchBar>,
    smooth_scroll: SmoothEditorScroll,
    minimap_state: Rc<RefCell<MinimapState>>,
    minimap_revision: u64,
    minimap_refresh_task: Option<Task<()>>,
    last_scrollbar_style: Option<ScrollbarStyle>,
    cached_char_advance: Option<(SharedString, Pixels, f64)>,
    empty_markers: Rc<Vec<(usize, Hsla)>>,
    decorations: TextDecorationCollection,
    cached_decorations: Vec<TextDecoration>,
    cached_minimap_spans: Vec<(Range<usize>, Hsla)>,
    last_decoration_colors: Option<(Hsla, Hsla, Hsla)>,
    last_header_text: String,
    last_job_text: String,
    severity_filter: LogSeverityFilter,
    last_filter: LogSeverityFilter,
    synced_raw_len: usize,
    synced_output_revision: u64,
    synced_reset_revision: u64,
    #[cfg(test)]
    synced_test_raw_snapshot: Vec<String>,
    cached_warning_count: usize,
    cached_error_count: usize,
    cached_highest_stage: Option<BuildStage>,
    last_documents_count: usize,
    last_generation: u64,
    links: Vec<LogFileLink>,
    #[cfg(test)]
    render_count: std::cell::Cell<usize>,
}

impl OutputPanel {
    #[cfg(test)]
    pub(crate) fn render_count(&self) -> usize {
        self.render_count.get()
    }

    #[cfg(test)]
    pub(crate) fn links(&self) -> &[LogFileLink] {
        &self.links
    }

    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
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
            shell,
            editor,
            search_bar,
            smooth_scroll,
            minimap_state: Rc::new(RefCell::new(MinimapState::default())),
            minimap_revision: 0,
            minimap_refresh_task: None,
            last_scrollbar_style: None,
            cached_char_advance: None,
            empty_markers: Rc::new(Vec::new()),
            decorations,
            cached_decorations: Vec::new(),
            cached_minimap_spans: Vec::new(),
            last_decoration_colors: None,
            last_header_text: String::new(),
            last_job_text: String::new(),
            severity_filter: LogSeverityFilter::All,
            last_filter: LogSeverityFilter::All,
            synced_raw_len: 0,
            synced_output_revision: 0,
            synced_reset_revision: 0,
            #[cfg(test)]
            synced_test_raw_snapshot: Vec::new(),
            cached_warning_count: 0,
            cached_error_count: 0,
            cached_highest_stage: None,
            last_documents_count: 0,
            last_generation: 0,
            links: Vec::new(),
            #[cfg(test)]
            render_count: std::cell::Cell::new(0),
        }
    }

    pub(crate) fn set_severity_filter(
        &mut self,
        filter: LogSeverityFilter,
        cx: &mut Context<Self>,
    ) {
        if self.severity_filter != filter {
            self.severity_filter = filter;
            cx.notify();
        }
    }

    pub(crate) fn clear_log(&mut self, cx: &mut Context<Self>) {
        self.shared.clear_job_output();
        cx.notify();
    }

    pub(crate) fn copy_log(&self, cx: &mut Context<Self>) {
        if self.last_job_text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(self.last_job_text.clone()));
    }

    fn link_at_offset(&self, offset: usize) -> Option<&LogFileLink> {
        self.links
            .iter()
            .find(|link| offset >= link.range.start && offset <= link.range.end)
    }

    fn link_on_line_at_offset(&self, offset: usize) -> Option<&LogFileLink> {
        self.links
            .iter()
            .find(|link| offset >= link.line_range.start && offset <= link.line_range.end)
    }

    fn navigate_to_link(&self, link: &LogFileLink, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        let file = link.file;
        let line = link.line;
        let col = link.col;
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.open_file_at_line_col(file, line, col, window, cx);
            });
        });
    }

    /// Processes a slice of raw log lines starting from `base_offset`, updating
    /// severity counts, highest detected build stage, filtered text, decorations,
    /// file links, and minimap highlight spans in a single pass.
    #[allow(clippy::too_many_arguments)]
    fn process_raw_lines(
        &self,
        lines: &[String],
        has_existing_output: bool,
        base_offset: usize,
        decoration_colors: (Hsla, Hsla, Hsla),
        warning_count: &mut usize,
        error_count: &mut usize,
        highest_stage: &mut Option<BuildStage>,
        out_text: &mut String,
        decorations: &mut Vec<TextDecoration>,
        links: &mut Vec<LogFileLink>,
        minimap_spans: &mut Vec<(Range<usize>, Hsla)>,
    ) {
        let (danger_color, warning_color, link_color) = decoration_colors;
        let mut has_output = has_existing_output;
        for line in lines {
            let severity = classify_log_line(line);
            match severity {
                LogLineSeverity::Error => *error_count += 1,
                LogLineSeverity::Warning => *warning_count += 1,
                LogLineSeverity::Info => {}
            }
            if let Some(stage) = detect_stage_in_line(line) {
                *highest_stage = Some(match *highest_stage {
                    Some(current) => current.max(stage),
                    None => stage,
                });
            }
            if !self.severity_filter.matches(severity) {
                continue;
            }
            if has_output {
                out_text.push('\n');
            }
            has_output = true;
            let start = base_offset + out_text.len();
            out_text.push_str(line);
            let end = base_offset + out_text.len();
            let line_color = match severity {
                LogLineSeverity::Error => Some(danger_color),
                LogLineSeverity::Warning => Some(warning_color),
                LogLineSeverity::Info => None,
            };
            if let Some(color) = line_color {
                decorations.push(TextDecoration::new(
                    start..end,
                    HighlightStyle {
                        color: Some(color),
                        ..Default::default()
                    },
                ));
                minimap_spans.push((start..end, color));
            }
            for reference in parse_file_references(line) {
                if let Some(file) = resolve_project_file(&reference.path, &self.shared) {
                    let link_range = (start + reference.range.start)..(start + reference.range.end);
                    decorations.push(TextDecoration::new(
                        link_range.clone(),
                        HighlightStyle {
                            color: Some(link_color),
                            underline: Some(UnderlineStyle {
                                thickness: px(1.),
                                color: Some(link_color),
                                wavy: false,
                            }),
                            ..Default::default()
                        },
                    ));
                    links.push(LogFileLink {
                        range: link_range,
                        line_range: start..end,
                        file,
                        line: reference.line,
                        col: reference.col,
                    });
                }
            }
        }
    }

    fn synchronize_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let decoration_colors = (cx.theme().danger, cx.theme().warning, cx.theme().link);
        let documents_count = self.shared.documents.borrow().iter().count();
        let generation = self.shared.generation.get();
        let meta_unchanged = self.last_header_text.is_empty()
            && self.last_decoration_colors == Some(decoration_colors)
            && self.last_filter == self.severity_filter
            && self.last_documents_count == documents_count
            && self.last_generation == generation;

        let output_revision = self.shared.job_output_revision.get();
        let reset_revision = self.shared.job_output_reset_revision.get();
        let raw_len = self.shared.job_output.borrow().len();

        let (revision_unchanged, prefix_intact) = {
            let rev_same = output_revision == self.synced_output_revision;
            let reset_same = reset_revision == self.synced_reset_revision;
            #[cfg(not(test))]
            {
                (rev_same, reset_same && raw_len >= self.synced_raw_len)
            }
            #[cfg(test)]
            {
                // In tests, helpers may mutate `shared.job_output` directly without bumping
                // `job_output_revision`; fall back to exact prefix check only when revision did
                // not advance.
                if !rev_same {
                    (false, reset_same && raw_len >= self.synced_raw_len)
                } else {
                    let raw_lines = self.shared.job_output.borrow();
                    let intact = raw_lines.len() >= self.synced_raw_len
                        && raw_lines[..self.synced_raw_len] == self.synced_test_raw_snapshot[..];
                    (intact && raw_lines.len() == self.synced_raw_len, intact)
                }
            }
        };

        // O(1) idle fast path: raw log unchanged since last sync.
        if meta_unchanged && revision_unchanged && raw_len == self.synced_raw_len {
            return;
        }

        // O(delta) append-only fast path for streaming build/sim output.
        if meta_unchanged
            && self.synced_raw_len > 0
            && raw_len > self.synced_raw_len
            && prefix_intact
        {
            let mut appended_text = String::new();
            let base_offset = self.last_job_text.len();
            let had_output = !self.last_job_text.is_empty();
            let prev_decorations_len = self.cached_decorations.len();
            let mut warning_count = self.cached_warning_count;
            let mut error_count = self.cached_error_count;
            let mut highest_stage = self.cached_highest_stage;
            let mut decorations = std::mem::take(&mut self.cached_decorations);
            let mut links = std::mem::take(&mut self.links);
            let mut minimap_spans = std::mem::take(&mut self.cached_minimap_spans);
            {
                let raw_lines = self.shared.job_output.borrow();
                self.process_raw_lines(
                    &raw_lines[self.synced_raw_len..],
                    had_output,
                    base_offset,
                    decoration_colors,
                    &mut warning_count,
                    &mut error_count,
                    &mut highest_stage,
                    &mut appended_text,
                    &mut decorations,
                    &mut links,
                    &mut minimap_spans,
                );
                #[cfg(test)]
                self.synced_test_raw_snapshot
                    .extend_from_slice(&raw_lines[self.synced_raw_len..]);
                self.synced_raw_len = raw_lines.len();
            }
            self.synced_output_revision = output_revision;
            self.synced_reset_revision = reset_revision;
            self.cached_warning_count = warning_count;
            self.cached_error_count = error_count;
            self.cached_highest_stage = highest_stage;
            self.cached_decorations = decorations;
            self.links = links;
            self.cached_minimap_spans = minimap_spans;

            if !appended_text.is_empty() {
                if self.last_job_text.is_empty() {
                    self.editor.update(cx, |state, cx| {
                        state.set_readonly(false, cx);
                        state.set_value(appended_text.clone(), window, cx);
                        state.set_readonly(true, cx);
                        let end = state.text().len();
                        state.set_selected_range(end..end, cx);
                        state.set_scroll_y_f64(-1_000_000_000.0, cx);
                    });
                    self.smooth_scroll.stop();
                } else {
                    let mut tailing_to_bottom = false;
                    self.editor.update(cx, |state, cx| {
                        let prev_scroll = state.scroll_offset();
                        let prev_scroll_y = state.scroll_y_f64();
                        let viewport_height =
                            f64::from(f32::from(state.input_bounds().size.height));
                        let content_height = state.content_height_f64();
                        let was_at_bottom = content_height <= viewport_height
                            || (-prev_scroll_y + viewport_height + 4.0) >= content_height;
                        let mut selections = state.selections();
                        let had_selection = selections
                            .iter()
                            .any(|(selection, _)| !selection.is_empty());

                        state.set_readonly(false, cx);
                        let end_utf16 = state.text().len_utf16();
                        let end_utf8 = state.text().len();
                        EntityInputHandler::replace_text_in_range(
                            state,
                            Some(end_utf16..end_utf16),
                            &appended_text,
                            window,
                            cx,
                        );
                        let new_len = state.text().len();
                        for (selection, _) in &mut selections {
                            *selection = adjust_selection_for_edit(
                                selection.clone(),
                                &(end_utf8..end_utf8),
                                appended_text.len(),
                                new_len,
                            );
                        }
                        state.set_readonly(true, cx);

                        if !(!had_selection && was_at_bottom) {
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
                self.last_job_text.push_str(&appended_text);
                self.minimap_revision = self.minimap_revision.wrapping_add(1);
                if self.cached_decorations.len() != prev_decorations_len {
                    self.decorations.set(self.cached_decorations.clone(), cx);
                }
            }
            return;
        }

        // Full rebuild path: log cleared/replaced/drained, filter changed, theme changed, or documents changed.
        let header_text = String::new();
        let mut job_text = String::new();
        let mut decorations = Vec::new();
        let mut links = Vec::new();
        let mut minimap_spans = Vec::new();
        let mut warning_count = 0usize;
        let mut error_count = 0usize;
        let mut highest_stage = None;
        {
            let raw_lines = self.shared.job_output.borrow();
            let est_bytes: usize = raw_lines.iter().map(|l| l.len() + 1).sum();
            job_text.reserve(est_bytes);
            self.process_raw_lines(
                &raw_lines,
                false,
                0,
                decoration_colors,
                &mut warning_count,
                &mut error_count,
                &mut highest_stage,
                &mut job_text,
                &mut decorations,
                &mut links,
                &mut minimap_spans,
            );
            self.synced_raw_len = raw_lines.len();
            #[cfg(test)]
            {
                self.synced_test_raw_snapshot = raw_lines.clone();
            }
        }
        self.synced_output_revision = output_revision;
        self.synced_reset_revision = reset_revision;
        self.cached_warning_count = warning_count;
        self.cached_error_count = error_count;
        self.cached_highest_stage = highest_stage;
        self.last_filter = self.severity_filter;
        self.last_documents_count = documents_count;
        self.last_generation = generation;
        self.links = links;
        self.cached_decorations = decorations.clone();
        self.cached_minimap_spans = minimap_spans;

        let colors_changed = self.last_decoration_colors != Some(decoration_colors);
        if header_text == self.last_header_text && job_text == self.last_job_text {
            self.decorations.set(decorations, cx);
            self.last_decoration_colors = Some(decoration_colors);
            if colors_changed {
                self.minimap_revision = self.minimap_revision.wrapping_add(1);
            }
            return;
        }
        if self.last_header_text.is_empty() && self.last_job_text.is_empty() {
            // An empty log is at its bottom, so a fresh build keeps tailing.
            self.editor.update(cx, |state, cx| {
                state.set_readonly(false, cx);
                state.set_value(job_text.clone(), window, cx);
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

    fn schedule_minimap_refresh(&mut self, cx: &mut Context<Self>) {
        if self.minimap_refresh_task.is_some() {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let snapshot = this
                .update(cx, |panel, cx| {
                    let fg = cx.theme().foreground;
                    (
                        panel.minimap_revision,
                        fg,
                        panel.last_job_text.clone(),
                        panel.cached_minimap_spans.clone(),
                    )
                })
                .ok();
            let Some((rev, fg, text, spans)) = snapshot else {
                return;
            };
            let built = cx
                .background_executor()
                .spawn(async move { MinimapSource::new(rev, text, spans, fg) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.minimap_refresh_task = None;
                panel
                    .minimap_state
                    .borrow_mut()
                    .install_source(rev, fg, built);
                cx.notify();
            });
        });
        self.minimap_refresh_task = Some(task);
    }

    fn render_toolbar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let border = theme.border;
        let bg = theme.background;
        let muted_fg = theme.muted_foreground;
        let danger = theme.danger;
        let warning = theme.warning;
        let success = theme.success;
        let primary = theme.primary;
        let foreground = theme.foreground;

        let total_lines = self.synced_raw_len;
        let warning_count = self.cached_warning_count;
        let error_count = self.cached_error_count;
        let stage_progress = {
            let last_build = self.shared.last_build.borrow();
            build_stage_progress(self.cached_highest_stage, last_build.as_ref())
        };
        let warnings_plus_count = warning_count + error_count;

        let all_label = if total_lines > 0 {
            format!("All ({total_lines})")
        } else {
            "All".to_owned()
        };
        let warn_label = if warnings_plus_count > 0 {
            format!("Warnings+ ({warnings_plus_count})")
        } else {
            "Warnings+".to_owned()
        };
        let err_label = if error_count > 0 {
            format!("Errors ({error_count})")
        } else {
            "Errors".to_owned()
        };

        let panel = cx.weak_entity();
        let filter_group = multi_slider(
            "output-filter-slider",
            vec![
                MultiSliderOption::new(LogSeverityFilter::All, all_label, "output-filter-all")
                    .aria_label("Filter build log: All"),
                MultiSliderOption::new(
                    LogSeverityFilter::WarningsAndErrors,
                    warn_label,
                    "output-filter-warnings",
                )
                .aria_label("Filter build log: Warnings+")
                .inactive_color((warnings_plus_count > 0).then_some(warning)),
                MultiSliderOption::new(
                    LogSeverityFilter::Errors,
                    err_label,
                    "output-filter-errors",
                )
                .aria_label("Filter build log: Errors")
                .inactive_color((error_count > 0).then_some(danger)),
            ],
            self.severity_filter,
            window,
            cx,
            move |filter, _window, cx| {
                let _ = panel.update(cx, |this, cx| this.set_severity_filter(filter, cx));
            },
        );

        let stage_bar = stage_progress.map(|progress| {
            let aria = progress.aria_label();
            let mut row = div()
                .id("output-build-stage-progress")
                .test_support()
                .aria_label(aria)
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .overflow_hidden()
                .whitespace_nowrap();
            for (index, step) in BuildStage::ALL.into_iter().enumerate() {
                if index > 0 {
                    row = row.child(div().text_color(muted_fg.alpha(0.6)).child("›"));
                }
                let state = progress.step_state(step);
                let (color, marker, bold) = match state {
                    StageStepState::Completed => (success, "✓ ", false),
                    StageStepState::Active => (primary, "● ", true),
                    StageStepState::Failed => (danger, "✕ ", true),
                    StageStepState::Cancelled => (warning, "− ", false),
                    StageStepState::Pending => (muted_fg.alpha(0.6), "", false),
                };
                row = row.child(
                    div()
                        .text_color(color)
                        .when(bold, |el| el.font_semibold())
                        .child(format!("{marker}{}", step.label())),
                );
            }
            row
        });

        let copy_disabled = self.last_job_text.is_empty();
        let clear_disabled = total_lines == 0;
        let copy_tooltip = if self.severity_filter == LogSeverityFilter::All {
            "Copy build log to clipboard"
        } else {
            "Copy filtered build log to clipboard"
        };

        let actions = div()
            .flex_none()
            .flex()
            .items_center()
            .gap_1()
            .child(
                ghost_button("output-copy-log", "Copy Log")
                    .small()
                    .disabled_flat(copy_disabled)
                    .icon(Icon::new(IconName::Copy).size(rems(0.8)))
                    .tooltip(copy_tooltip)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy_log(cx);
                    })),
            )
            .child(
                ghost_button("output-clear-log", "Clear")
                    .small()
                    .disabled_flat(clear_disabled)
                    .icon(Icon::new(IconName::Close).size(rems(0.8)))
                    .tooltip("Clear build log")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.clear_log(cx);
                    })),
            );

        div()
            .id("output-toolbar")
            .test_support()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(border)
            .bg(bg)
            .text_color(foreground)
            .child(filter_group)
            .children(stage_bar)
            .child(actions)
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
            let cached = self.minimap_state.borrow().cached_source();
            let needs_refresh = self
                .minimap_state
                .borrow()
                .needs_source_refresh(self.minimap_revision, foreground);
            let source = match cached {
                Some(existing) if needs_refresh => {
                    self.schedule_minimap_refresh(cx);
                    existing
                }
                Some(existing) => existing,
                None => {
                    let text = self.last_job_text.clone();
                    let spans = self.cached_minimap_spans.clone();
                    self.minimap_state.borrow_mut().ensure_source(
                        self.minimap_revision,
                        foreground,
                        || (text, spans),
                    )
                }
            };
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
        let editor_container = div()
            .flex_1()
            .h_full()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    if this.links.is_empty() {
                        return;
                    }
                    let (offset, has_selection) = {
                        let state = this.editor.read(cx);
                        let (offset, _) = state.index_for_mouse_position(event.position);
                        (offset, !state.selected_range().is_empty())
                    };
                    let target = if event.click_count >= 2 {
                        this.link_on_line_at_offset(offset).cloned()
                    } else if !has_selection {
                        this.link_at_offset(offset).cloned()
                    } else {
                        None
                    };
                    if let Some(link) = target {
                        this.navigate_to_link(&link, window, cx);
                    }
                }),
            )
            .child(editor_view);
        let mut output_row = div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(editor_container);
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
        let toolbar = self.render_toolbar(window, cx);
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
            .child(toolbar)
            .child(self.search_bar.clone())
            .child(output_row)
    }
}

#[cfg(test)]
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

pub(crate) fn classify_log_line(line: &str) -> LogLineSeverity {
    let trimmed = line.trim_start();
    if trimmed.starts_with("ERROR")
        || trimmed.starts_with("Error:")
        || trimmed.starts_with("error:")
        || trimmed.starts_with("FATAL")
        || trimmed.starts_with("Job failed")
        || trimmed.starts_with("@E:")
        || trimmed.contains(": error:")
    {
        LogLineSeverity::Error
    } else if trimmed.starts_with("CRITICAL WARNING")
        || trimmed.starts_with("WARNING")
        || trimmed.starts_with("Warning:")
        || trimmed.starts_with("warning:")
        || trimmed.starts_with("@W:")
        || trimmed.contains(": warning:")
    {
        LogLineSeverity::Warning
    } else {
        LogLineSeverity::Info
    }
}

#[cfg(test)]
fn log_line_color(line: &str, cx: &App) -> Option<Hsla> {
    match classify_log_line(line) {
        LogLineSeverity::Error => Some(cx.theme().danger),
        LogLineSeverity::Warning => Some(cx.theme().warning),
        LogLineSeverity::Info => None,
    }
}

/// Zero-allocation ASCII case-insensitive substring check (`needle` must be lowercase ASCII).
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    let first = n[0];
    let last_start = h.len() - n.len();
    for i in 0..=last_start {
        if h[i].to_ascii_lowercase() == first
            && h[i + 1..i + n.len()]
                .iter()
                .zip(&n[1..])
                .all(|(&hb, &nb)| hb.to_ascii_lowercase() == nb)
        {
            return true;
        }
    }
    false
}

/// Zero-allocation ASCII case-insensitive prefix check (`prefix` must be lowercase ASCII).
fn starts_with_ascii_ci(haystack: &str, prefix: &str) -> bool {
    let h = haystack.as_bytes();
    let p = prefix.as_bytes();
    h.len() >= p.len()
        && h[..p.len()]
            .iter()
            .zip(p)
            .all(|(&hb, &pb)| hb.to_ascii_lowercase() == pb)
}

pub(crate) fn detect_stage_in_line(line: &str) -> Option<BuildStage> {
    if contains_ascii_ci(line, "write_bitstream")
        || contains_ascii_ci(line, "writing bitstream")
        || contains_ascii_ci(line, "starting icepack")
        || contains_ascii_ci(line, "icepack ")
        || contains_ascii_ci(line, "starting fasm2frames")
        || contains_ascii_ci(line, "fasm2frames")
        || contains_ascii_ci(line, "starting xc7frames2bit")
        || contains_ascii_ci(line, "xc7frames2bit")
        || contains_ascii_ci(line, "running bitmap")
        || contains_ascii_ci(line, "bitmap ")
        || starts_with_ascii_ci(line, "bitstream:")
        || starts_with_ascii_ci(line, "build completed:")
    {
        return Some(BuildStage::Bitstream);
    }
    if contains_ascii_ci(line, "opt_design")
        || contains_ascii_ci(line, "place_design")
        || contains_ascii_ci(line, "route_design")
        || contains_ascii_ci(line, "phys_opt_design")
        || contains_ascii_ci(line, "report_timing_summary")
        || contains_ascii_ci(line, "report_utilization")
        || contains_ascii_ci(line, "starting nextpnr")
        || contains_ascii_ci(line, "nextpnr-ice40")
        || contains_ascii_ci(line, "nextpnr-xilinx")
        || contains_ascii_ci(line, "sbtplacer")
        || contains_ascii_ci(line, "sbrouter")
        || contains_ascii_ci(line, "icecube2 placer")
        || contains_ascii_ci(line, "icecube2 packer")
        || contains_ascii_ci(line, "icecube2 router")
    {
        return Some(BuildStage::PlaceAndRoute);
    }
    if contains_ascii_ci(line, "synth_design")
        || contains_ascii_ci(line, "synth_ip")
        || contains_ascii_ci(line, "starting yosys")
        || contains_ascii_ci(line, "yosys ")
        || contains_ascii_ci(line, "icecube2 synthesis")
        || contains_ascii_ci(line, "synpwrap")
        || contains_ascii_ci(line, "synplify")
        || contains_ascii_ci(line, "edifparser")
    {
        return Some(BuildStage::Synthesize);
    }
    if contains_ascii_ci(line, "create_project")
        || contains_ascii_ci(line, "read_verilog")
        || contains_ascii_ci(line, "read_xdc")
        || contains_ascii_ci(line, "translating")
        || contains_ascii_ci(line, "staging sources")
    {
        return Some(BuildStage::Translate);
    }
    None
}

fn build_stage_progress(
    highest_stage: Option<BuildStage>,
    build_state: Option<&BuildState>,
) -> Option<BuildStageProgress> {
    match build_state {
        Some(BuildState::Running) => Some(BuildStageProgress {
            stage: highest_stage.unwrap_or(BuildStage::Translate),
            outcome: BuildStageOutcome::Running,
        }),
        Some(BuildState::Succeeded { .. }) => Some(BuildStageProgress {
            stage: BuildStage::Bitstream,
            outcome: BuildStageOutcome::Succeeded,
        }),
        Some(BuildState::Failed(_)) => Some(BuildStageProgress {
            stage: highest_stage.unwrap_or(BuildStage::Translate),
            outcome: BuildStageOutcome::Failed,
        }),
        Some(BuildState::Cancelled) => Some(BuildStageProgress {
            stage: highest_stage.unwrap_or(BuildStage::Translate),
            outcome: BuildStageOutcome::Cancelled,
        }),
        Some(BuildState::Previous { .. }) | None => highest_stage.map(|stage| BuildStageProgress {
            stage,
            outcome: if stage == BuildStage::Bitstream {
                BuildStageOutcome::Succeeded
            } else {
                BuildStageOutcome::Running
            },
        }),
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn detect_build_stage(
    lines: &[String],
    build_state: Option<&BuildState>,
) -> Option<BuildStageProgress> {
    let mut highest_stage: Option<BuildStage> = None;
    for line in lines {
        if let Some(stage) = detect_stage_in_line(line) {
            highest_stage = Some(match highest_stage {
                Some(current) => current.max(stage),
                None => stage,
            });
        }
    }
    build_stage_progress(highest_stage, build_state)
}

static PYTHON_TRACEBACK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"File "([^"\r\n]+\.(?:py|luc|sv|svh|v|vh|acf|xdc|pcf|sdc|alp|xci))", line (\d+)"#)
        .expect("valid python file reference regex")
});

static QUOTED_FILE_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""([^"\r\n]+\.(?:luc|sv|svh|v|vh|acf|xdc|pcf|sdc|py|alp|xci))":(\d+)(?::(\d+))?"#)
        .expect("valid quoted file reference regex")
});

static FILE_REF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)((?:[A-Za-z]:[\\/]|[\\/])?[A-Za-z0-9_.\-\\/]+\.(?:luc|sv|svh|v|vh|acf|xdc|pcf|sdc|py|alp|xci)):(\d+)(?::(\d+))?"#,
    )
    .expect("valid file reference regex")
});

pub(crate) fn parse_file_references(line: &str) -> Vec<ParsedFileRef> {
    // Fast prefilter: every supported pattern requires a file extension ('.')
    // and either a line delimiter (':') or Python traceback's `", line `.
    if !line.as_bytes().contains(&b'.')
        || (!line.as_bytes().contains(&b':') && !line.contains("\", line "))
    {
        return Vec::new();
    }
    let mut results: Vec<ParsedFileRef> = Vec::new();
    let overlaps = |range: &Range<usize>, existing: &[ParsedFileRef]| {
        existing
            .iter()
            .any(|item| range.start < item.range.end && item.range.start < range.end)
    };

    for caps in PYTHON_TRACEBACK_RE.captures_iter(line) {
        let Some(full) = caps.get(0) else { continue };
        let Some(path_match) = caps.get(1) else {
            continue;
        };
        let Ok(line_num) = caps[2].parse::<u32>() else {
            continue;
        };
        if line_num == 0 {
            continue;
        }
        let range = full.range();
        if !overlaps(&range, &results) {
            results.push(ParsedFileRef {
                range,
                path: path_match.as_str().to_owned(),
                line: line_num,
                col: None,
            });
        }
    }

    for caps in QUOTED_FILE_REF_RE.captures_iter(line) {
        let Some(full) = caps.get(0) else { continue };
        let Some(path_match) = caps.get(1) else {
            continue;
        };
        let Ok(line_num) = caps[2].parse::<u32>() else {
            continue;
        };
        if line_num == 0 {
            continue;
        }
        let col = caps
            .get(3)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .filter(|c| *c > 0);
        let range = full.range();
        if !overlaps(&range, &results) {
            results.push(ParsedFileRef {
                range,
                path: path_match.as_str().to_owned(),
                line: line_num,
                col,
            });
        }
    }

    for caps in FILE_REF_RE.captures_iter(line) {
        let Some(full) = caps.get(0) else { continue };
        let Some(path_match) = caps.get(1) else {
            continue;
        };
        let Ok(line_num) = caps[2].parse::<u32>() else {
            continue;
        };
        if line_num == 0 {
            continue;
        }
        let col = caps
            .get(3)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .filter(|c| *c > 0);
        let range = full.range();
        if !overlaps(&range, &results) {
            results.push(ParsedFileRef {
                range,
                path: path_match.as_str().to_owned(),
                line: line_num,
                col,
            });
        }
    }

    results.sort_by_key(|item| item.range.start);
    results
}

fn normalize_path_str(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').replace('\\', "/");
    trimmed.strip_prefix("./").unwrap_or(&trimmed).to_owned()
}

fn strip_staged_numeric_prefix(file_name: &str) -> &str {
    if let Some((prefix, rest)) = file_name.split_once('_')
        && !prefix.is_empty()
        && prefix.chars().all(|ch| ch.is_ascii_digit())
    {
        return rest;
    }
    file_name
}

pub(crate) fn resolve_project_file(path_str: &str, shared: &SharedWorkspace) -> Option<FileId> {
    let normalized = normalize_path_str(path_str);
    if normalized.is_empty() {
        return None;
    }
    let root = shared
        .session
        .borrow()
        .as_ref()
        .and_then(|session| session.info.path.parent().map(Path::to_path_buf));
    let documents = shared.documents.borrow();

    // 1. Exact path match (normalized) or project-root joined match.
    for doc in documents.iter() {
        let doc_norm = normalize_path_str(&doc.path.to_string_lossy());
        if doc_norm == normalized {
            return Some(doc.id);
        }
        if let Some(root) = &root
            && let Ok(rel) = doc.path.strip_prefix(root)
        {
            let rel_norm = normalize_path_str(&rel.to_string_lossy());
            if rel_norm == normalized {
                return Some(doc.id);
            }
        }
    }

    // 2. Suffix match (e.g. `source/foo.luc` matching `/tmp/proj/source/foo.luc`).
    let suffix = format!("/{normalized}");
    for doc in documents.iter() {
        let doc_norm = normalize_path_str(&doc.path.to_string_lossy());
        if doc_norm.ends_with(&suffix) {
            return Some(doc.id);
        }
    }

    // 3. Basename match (including staged build names like `0_alchitry_top.sv` -> `alchitry_top.sv` / `alchitry_top.luc`).
    let file_name = normalized.rsplit('/').next()?;
    let unprefixed = strip_staged_numeric_prefix(file_name);
    for doc in documents.iter() {
        if let Some(doc_name) = doc.path.file_name().and_then(|n| n.to_str())
            && (doc_name == file_name || doc_name == unprefixed)
        {
            return Some(doc.id);
        }
    }
    if let Some(stem) = unprefixed.strip_suffix(".sv") {
        let lucid_name = format!("{stem}.luc");
        for doc in documents.iter() {
            if doc.path.file_name().and_then(|n| n.to_str()) == Some(lucid_name.as_str()) {
                return Some(doc.id);
            }
        }
    }
    None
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

    use super::{
        BuildStage, BuildStageOutcome, BuildStageProgress, LogLineSeverity, LogSeverityFilter,
        adjust_selection_for_edit, classify_log_line, detect_build_stage, job_output_matches_text,
        log_line_color, parse_file_references,
    };
    use crate::workspace::BuildState;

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

    #[test]
    fn classify_log_line_and_severity_filter_cover_toolchains() {
        assert_eq!(
            classify_log_line("ERROR: [Synth 8-123] syntax error [source/top.sv:14]"),
            LogLineSeverity::Error
        );
        assert_eq!(
            classify_log_line("@E: CS187 :\"source/top.sv\":12:0:12:5|syntax error"),
            LogLineSeverity::Error
        );
        assert_eq!(
            classify_log_line("source/foo.sv:12:4: error: undeclared identifier"),
            LogLineSeverity::Error
        );
        assert_eq!(
            classify_log_line("WARNING: [Constraints 18-5210] no constraints"),
            LogLineSeverity::Warning
        );
        assert_eq!(
            classify_log_line("source/foo.sv:8:2: warning: unused net"),
            LogLineSeverity::Warning
        );
        assert_eq!(
            classify_log_line("INFO: synth_design completed"),
            LogLineSeverity::Info
        );

        assert!(LogSeverityFilter::All.matches(LogLineSeverity::Info));
        assert!(LogSeverityFilter::All.matches(LogLineSeverity::Warning));
        assert!(LogSeverityFilter::All.matches(LogLineSeverity::Error));
        assert!(!LogSeverityFilter::WarningsAndErrors.matches(LogLineSeverity::Info));
        assert!(LogSeverityFilter::WarningsAndErrors.matches(LogLineSeverity::Warning));
        assert!(LogSeverityFilter::WarningsAndErrors.matches(LogLineSeverity::Error));
        assert!(!LogSeverityFilter::Errors.matches(LogLineSeverity::Info));
        assert!(!LogSeverityFilter::Errors.matches(LogLineSeverity::Warning));
        assert!(LogSeverityFilter::Errors.matches(LogLineSeverity::Error));
    }

    #[test]
    fn parse_file_references_extracts_common_toolchain_patterns() {
        let refs = parse_file_references("ERROR: undeclared signal at source/foo.luc:12:4");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].path, "source/foo.luc");
        assert_eq!(refs[0].line, 12);
        assert_eq!(refs[0].col, Some(4));

        let bracketed = parse_file_references(
            "ERROR: [Synth 8-6859] multi-driven net [/tmp/proj/source/top.sv:42]",
        );
        assert_eq!(bracketed.len(), 1);
        assert_eq!(bracketed[0].path, "/tmp/proj/source/top.sv");
        assert_eq!(bracketed[0].line, 42);
        assert_eq!(bracketed[0].col, None);

        let paren = parse_file_references("ERROR: invalid constraint (alchitry.acf:15)");
        assert_eq!(paren.len(), 1);
        assert_eq!(paren[0].path, "alchitry.acf");
        assert_eq!(paren[0].line, 15);
        assert_eq!(paren[0].col, None);

        let synplify = parse_file_references("@E: CS187 :\"source/top.sv\":12:5:12:8|syntax error");
        assert_eq!(synplify.len(), 1);
        assert_eq!(synplify[0].path, "source/top.sv");
        assert_eq!(synplify[0].line, 12);
        assert_eq!(synplify[0].col, Some(5));

        let python =
            parse_file_references("  File \"/tmp/proj/testbench/test_a.py\", line 18, in run");
        assert_eq!(python.len(), 1);
        assert_eq!(python[0].path, "/tmp/proj/testbench/test_a.py");
        assert_eq!(python[0].line, 18);

        let windows = parse_file_references(r"ERROR: C:\proj\source\blinker.luc:9:2 failed");
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].path, r"C:\proj\source\blinker.luc");
        assert_eq!(windows[0].line, 9);
        assert_eq!(windows[0].col, Some(2));

        // Timestamps and non-file colons must not match.
        assert!(parse_file_references("INFO: [Synth 8-6155] done at 12:34:56").is_empty());
    }

    #[test]
    fn detect_build_stage_tracks_vivado_yosys_nextpnr_and_icecube_flows() {
        let empty: Vec<String> = Vec::new();
        assert_eq!(detect_build_stage(&empty, None), None);
        assert_eq!(
            detect_build_stage(&empty, Some(&BuildState::Running)),
            Some(BuildStageProgress {
                stage: BuildStage::Translate,
                outcome: BuildStageOutcome::Running,
            })
        );

        let vivado = vec![
            "create_project -in_memory -part xc7a35tftg256-1".to_owned(),
            "Command: synth_design -top alchitry_top".to_owned(),
            "Command: place_design".to_owned(),
        ];
        assert_eq!(
            detect_build_stage(&vivado, Some(&BuildState::Running)),
            Some(BuildStageProgress {
                stage: BuildStage::PlaceAndRoute,
                outcome: BuildStageOutcome::Running,
            })
        );

        let yosys_fail = vec![
            "Starting Yosys (slang)...".to_owned(),
            "ERROR: syntax".to_owned(),
        ];
        assert_eq!(
            detect_build_stage(
                &yosys_fail,
                Some(&BuildState::Failed("Yosys failed".to_owned()))
            ),
            Some(BuildStageProgress {
                stage: BuildStage::Synthesize,
                outcome: BuildStageOutcome::Failed,
            })
        );

        let ice_done = vec![
            "Starting Yosys (slang)...".to_owned(),
            "Starting nextpnr-ice40...".to_owned(),
            "Starting icepack...".to_owned(),
        ];
        assert_eq!(
            detect_build_stage(
                &ice_done,
                Some(&BuildState::Succeeded {
                    timing: None,
                    utilization: None,
                })
            ),
            Some(BuildStageProgress {
                stage: BuildStage::Bitstream,
                outcome: BuildStageOutcome::Succeeded,
            })
        );
    }
}
