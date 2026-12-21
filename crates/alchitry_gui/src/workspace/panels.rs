use std::{cell::RefCell, ops::Range, path::Path, rc::Rc};

use alchitry_diagnostics::{Diagnostic, FileId, Severity};
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        input::{Replace, Search},
    },
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{
            Editor, EditorState, RopeExt, TextDecoration, TextDecorationCollection,
            default_context_menu,
        },
        scroll::ScrollableElement,
    },
    *,
};

use super::{
    BuildState, SharedWorkspace, WorkspaceShell, actions::ToggleBuildLogLineWrap,
    editor::minimal_text_edit,
};
use crate::settings::ScrollbarStyle;
use crate::ui::{
    EditorSearchBar, Minimap, MinimapState, SmoothEditorScroll, SmoothScrollEditor,
    SmoothScrollExt, SmoothScrollHandle, horizontal_only_scrollbar_renderer,
};

pub(crate) struct ProjectSummaryPanel {
    pub(super) focus_handle: FocusHandle,
    pub(super) shared: SharedWorkspace,
    pub(super) shell: WeakEntity<WorkspaceShell>,
    pub(crate) scroll: SmoothScrollHandle,
}

/// One live analysis problem as listed in the project summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SummaryProblem {
    pub(crate) file: FileId,
    pub(crate) offset: usize,
    pub(crate) severity: Severity,
    pub(crate) message: String,
    pub(crate) location: String,
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
    }
}

impl ProjectSummaryPanel {
    pub(crate) fn problems(&self) -> Vec<SummaryProblem> {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return Vec::new();
        };
        let root = session.info.path.parent().map(Path::to_path_buf);
        let documents = self.shared.documents.borrow();
        let mut diagnostics: Vec<Diagnostic> = session.analysis.diagnostics();
        diagnostics.sort_by_key(|diagnostic| {
            let path = documents
                .get(diagnostic.file)
                .map(|document| document.path.clone());
            (
                severity_rank(diagnostic.severity),
                path,
                diagnostic.range.start(),
            )
        });
        diagnostics
            .into_iter()
            .map(|diagnostic| {
                let offset = u32::from(diagnostic.range.start()) as usize;
                let location = match documents.get(diagnostic.file) {
                    Some(document) => {
                        let path = root
                            .as_deref()
                            .and_then(|root| document.path.strip_prefix(root).ok())
                            .unwrap_or(&document.path);
                        let (line, column) = line_column(&document.text, offset);
                        format!("{}:{line}:{column}", path.display())
                    }
                    None => "Unknown file".to_owned(),
                };
                SummaryProblem {
                    file: diagnostic.file,
                    offset,
                    severity: diagnostic.severity,
                    message: diagnostic.message,
                    location,
                }
            })
            .collect()
    }
}

fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    (line, before[line_start..].chars().count() + 1)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return div()
                    .flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .child("Open or create a project to see its summary.")
                    .into_any_element();
            };
            let board = session
                .info
                .board
                .map(|board| board.name())
                .unwrap_or("Unknown");
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x_4()
                .gap_y_1()
                .child(
                    div()
                        .text_base()
                        .font_semibold()
                        .child(session.info.name.clone()),
                )
                .child(format!("Board: {board}"))
                .child(format!(
                    "Top module: {}",
                    session.info.top.as_deref().unwrap_or("Not selected")
                ))
                .child(format!("{} project files", session.info.files.len()))
        };
        let problems = self.problems();
        let errors = problems
            .iter()
            .filter(|problem| problem.severity == Severity::Error)
            .count();
        let warnings = problems
            .iter()
            .filter(|problem| problem.severity == Severity::Warning)
            .count();
        let plural = |count: usize, word: &str| {
            format!("{count} {word}{}", if count == 1 { "" } else { "s" })
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hover_bg = theme.muted;
        let (build_status, build_status_color, timing, utilization, build_started) =
            match self.shared.last_build.borrow().clone() {
                None => ("Not built".to_owned(), muted, None, None, false),
                Some(BuildState::Running) => {
                    ("Running".to_owned(), theme.warning, None, None, true)
                }
                Some(BuildState::Succeeded {
                    timing,
                    utilization,
                }) => (
                    "Succeeded".to_owned(),
                    theme.success,
                    timing,
                    utilization,
                    true,
                ),
                Some(BuildState::Previous {
                    timing,
                    utilization,
                }) => (
                    "Previous build".to_owned(),
                    muted,
                    timing,
                    utilization,
                    true,
                ),
                Some(BuildState::Failed(error)) => {
                    (format!("Failed: {error}"), theme.danger, None, None, true)
                }
                Some(BuildState::Cancelled) => {
                    ("Cancelled".to_owned(), theme.warning, None, None, true)
                }
            };
        let status_line = div()
            .id("summary-build-status")
            .test_support()
            .aria_label(format!("Build status: {build_status}"))
            .text_color(build_status_color)
            .child(format!("Build · {build_status}"));
        let timing_line = if let Some(timing) = timing {
            let mut label = format!(
                "Timing {}",
                if timing.constraints_met {
                    "met"
                } else {
                    "not met"
                }
            );
            if let Some(wns) = timing.wns_ns {
                label.push_str(&format!(" · WNS {wns:.3} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                label.push_str(&format!(" · TNS {tns:.3} ns"));
            }
            Some(
                div()
                    .id("summary-timing")
                    .test_support()
                    .aria_label(label.clone())
                    .text_color(if timing.constraints_met {
                        theme.success
                    } else {
                        theme.danger
                    })
                    .child(label),
            )
        } else if build_started && matches!(build_status.as_str(), "Succeeded" | "Previous build") {
            Some(
                div()
                    .id("summary-timing")
                    .test_support()
                    .aria_label("Timing report not found")
                    .text_color(muted)
                    .child("Timing report not found"),
            )
        } else {
            None
        };
        let utilization_rows = utilization
            .map(|summary| {
                summary
                    .resources
                    .into_iter()
                    .enumerate()
                    .map(|(index, resource)| {
                        let percent = resource.percent();
                        let count = |value: f64| {
                            if value.fract() == 0.0 {
                                format!("{value:.0}")
                            } else {
                                format!("{value:.1}")
                            }
                        };
                        let label = match (resource.available, percent) {
                            (Some(available), Some(percent)) => format!(
                                "{} {} / {} ({percent:.1}%)",
                                resource.name,
                                count(resource.used),
                                count(available)
                            ),
                            (Some(available), None) => format!(
                                "{} {} / {}",
                                resource.name,
                                count(resource.used),
                                count(available)
                            ),
                            (None, _) => format!("{} {}", resource.name, count(resource.used)),
                        };
                        let bar_color = match percent {
                            Some(percent) if percent >= 100.0 => theme.danger,
                            Some(percent) if percent >= 80.0 => theme.warning,
                            Some(_) => theme.success,
                            None => muted,
                        };
                        let fraction = percent.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
                        let bar = div()
                            .id(format!("summary-utilization-bar-{index}"))
                            .test_support()
                            .w_full()
                            .h(px(3.))
                            .rounded_sm()
                            .bg(theme.border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id(format!("summary-utilization-fill-{index}"))
                                    .test_support()
                                    .h_full()
                                    .w(relative(fraction as f32))
                                    .bg(bar_color),
                            );
                        div()
                            .id(format!("summary-utilization-{index}"))
                            .test_support()
                            .aria_label(label.clone())
                            .flex()
                            .flex_col()
                            .gap_y_1()
                            .rounded_sm()
                            .bg(theme.muted)
                            .px_2()
                            .py_1()
                            .child(label)
                            .child(bar)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let build_section = div()
            .flex()
            .flex_col()
            .gap_y_1()
            .child(status_line.font_semibold())
            .children(timing_line)
            .child(div().flex().flex_wrap().gap_2().children(utilization_rows));
        let rows = problems.into_iter().enumerate().map(|(index, problem)| {
            let (label, color) = match problem.severity {
                Severity::Error => ("Error", theme.danger),
                Severity::Warning => ("Warning", theme.warning),
                Severity::Info => ("Info", theme.info),
            };
            let shell = self.shell.clone();
            let shared = self.shared.clone();
            let file = problem.file;
            let offset = problem.offset;
            div()
                .id(("summary-problem", index))
                .test_support()
                .aria_label(format!("{label}: {}", problem.message))
                .flex()
                .items_baseline()
                .gap_2()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .hover(move |row| row.bg(hover_bg))
                // The label column scales with the window's rem size (which tracks the
                // theme font size) so a larger UI font cannot split it onto two lines.
                .child(
                    div()
                        .id(("summary-problem-label", index))
                        .test_support()
                        .flex_none()
                        .w(rems(4.))
                        .whitespace_nowrap()
                        .text_color(color)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(problem.message))
                .child(div().flex_none().text_color(muted).child(problem.location))
                .on_click(move |_, window, cx| {
                    let shell = shell.clone();
                    let shared = shared.clone();
                    // Navigate after this panel's listener has released it.
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            *shared.active_file.borrow_mut() = Some(file);
                            if let Some(panel) = shell.open_file(file, window, cx) {
                                let editor = panel.read(cx).editor.clone();
                                editor.update(cx, |state, cx| {
                                    let offset = offset.min(state.text().len());
                                    state.set_selected_range(offset..offset, cx);
                                });
                            }
                        });
                    });
                })
        });
        div()
            .id("project-summary-region")
            .test_support()
            .size_full()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("project-summary")
                    .test_support()
                    .size_full()
                    .min_h_0()
                    .child(
                        div()
                            .id("project-summary-scroll")
                            .size_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .text_sm()
                            .child(div().flex_none().px_3().pt_2().pb_1().child(header))
                            .child(div().flex_none().px_3().py_1().child(build_section))
                            .child(
                                div()
                                    .id("summary-problem-count")
                                    .test_support()
                                    .flex_none()
                                    .px_3()
                                    .pb_1()
                                    .font_semibold()
                                    .aria_label(format!(
                                        "Problems: {}, {}",
                                        plural(errors, "error"),
                                        plural(warnings, "warning")
                                    ))
                                    .child(format!(
                                        "Problems · {} · {}",
                                        plural(errors, "error"),
                                        plural(warnings, "warning")
                                    )),
                            )
                            .child(
                                div()
                                    .id("summary-problems")
                                    .test_support()
                                    .flex_none()
                                    .px_1()
                                    .pb_2()
                                    .children(rows),
                            )
                            .smooth_scroll(&self.scroll),
                    ),
            )
            // Added to the fixed wrapper so the scrollbar stays in place while
            // scrolling and paints on top of the rows, including hover backgrounds.
            .vertical_scrollbar(self.scroll.scroll_handle())
            .into_any_element()
    }
}

pub(crate) struct OutputPanel {
    pub(super) shared: SharedWorkspace,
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
            let scrollbar_renderer =
                (scrollbar_style == ScrollbarStyle::Minimap).then(horizontal_only_scrollbar_renderer);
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
                Some((family, size, advance))
                    if *family == font_family && *size == font_size =>
                {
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
    use super::job_output_matches_text;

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
}
