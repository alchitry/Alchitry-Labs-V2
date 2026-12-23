use std::{
    collections::{HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::PathBuf,
};

use alchitry_diagnostics::FileId;
use gpui_kit::{
    base::{
        Disableable, StyledExt, TestSupportExt,
        input::{Escape, IndentInline, OutdentInline},
    },
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::Button,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{Input, InputEvent, InputState},
        label::Label,
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::search::{ProjectSearchOptions, ProjectSearchResults, search_documents},
    ui::{SmoothScrollExt, SmoothScrollHandle, toggle_icon_button},
    workspace::{SharedWorkspace, WorkspaceShell},
};

const PROJECT_SEARCH_CONTEXT: &str = "AlchitryProjectSearch";

#[derive(Clone, Debug, PartialEq, Eq)]
struct SearchCacheKey {
    query: String,
    options: ProjectSearchOptions,
    documents_fingerprint: u64,
}

pub(crate) struct ProjectSearchPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    pub(crate) query_input: Entity<InputState>,
    pub(crate) replace_input: Entity<InputState>,
    scroll: SmoothScrollHandle,
    replace_expanded: bool,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    collapsed_files: HashSet<FileId>,
    results: ProjectSearchResults,
    last_cache_key: Option<SearchCacheKey>,
    replace_feedback: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl ProjectSearchPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search in project…"));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with…"));

        let query_sub = cx.subscribe_in(
            &query_input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.replace_feedback = None;
                    this.recompute_if_needed(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.recompute_if_needed(cx);
                    this.open_first_match(window, cx);
                }
                _ => {}
            },
        );
        let replace_sub = cx.subscribe_in(
            &replace_input,
            window,
            |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.replace_feedback = None;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.trigger_replace_all(window, cx);
                }
                _ => {}
            },
        );

        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            query_input,
            replace_input,
            scroll: SmoothScrollHandle::default(),
            replace_expanded: false,
            case_sensitive: false,
            whole_word: false,
            regex: false,
            collapsed_files: HashSet::new(),
            results: ProjectSearchResults::default(),
            last_cache_key: None,
            replace_feedback: None,
            _subscriptions: vec![query_sub, replace_sub],
        }
    }

    pub(crate) fn activate_search(
        &mut self,
        initial_query: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace_feedback = None;
        self.query_input.update(cx, |input, cx| {
            input.focus(window, cx);
            if let Some(query) = initial_query.filter(|text| !text.is_empty()) {
                input.set_value(query, window, cx);
            }
            input.select_all(window, cx);
        });
        self.invalidate_cache();
        self.recompute_if_needed(cx);
        cx.notify();
    }

    pub(crate) fn on_project_changed(&mut self, cx: &mut Context<Self>) {
        self.collapsed_files.clear();
        self.replace_feedback = None;
        self.scroll.reset_to_origin();
        self.invalidate_cache();
        self.recompute_if_needed(cx);
        cx.notify();
    }

    pub(crate) fn options(&self) -> ProjectSearchOptions {
        ProjectSearchOptions {
            case_sensitive: self.case_sensitive,
            whole_word: self.whole_word,
            regex: self.regex,
        }
    }

    #[cfg(test)]
    pub(crate) fn results(&self) -> &ProjectSearchResults {
        &self.results
    }

    #[cfg(test)]
    pub(crate) fn is_replace_expanded(&self) -> bool {
        self.replace_expanded
    }

    #[cfg(test)]
    pub(crate) fn replace_feedback(&self) -> Option<&str> {
        self.replace_feedback.as_deref()
    }

    fn invalidate_cache(&mut self) {
        self.last_cache_key = None;
    }

    fn documents_fingerprint(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        if let Some(root) = self.project_root() {
            root.hash(&mut hasher);
        }
        let documents = self.shared.documents.borrow();
        for doc in documents.iter() {
            doc.id.0.hash(&mut hasher);
            doc.revision.hash(&mut hasher);
            doc.read_only.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn project_root(&self) -> Option<PathBuf> {
        self.shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.path.parent().map(PathBuf::from))
    }

    fn recompute_if_needed(&mut self, cx: &App) {
        let query = self.query_input.read(cx).value().to_string();
        let options = self.options();
        let key = SearchCacheKey {
            query: query.clone(),
            options,
            documents_fingerprint: self.documents_fingerprint(),
        };
        if self.last_cache_key.as_ref() == Some(&key) {
            return;
        }
        let root = self.project_root();
        let documents = self.shared.documents.borrow();
        self.results = search_documents(&documents, root.as_deref(), &query, options);
        self.last_cache_key = Some(key);
    }

    fn toggle_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.case_sensitive = !self.case_sensitive;
        self.replace_feedback = None;
        self.invalidate_cache();
        self.recompute_if_needed(cx);
        cx.notify();
    }

    fn toggle_whole_word(&mut self, cx: &mut Context<Self>) {
        self.whole_word = !self.whole_word;
        self.replace_feedback = None;
        self.invalidate_cache();
        self.recompute_if_needed(cx);
        cx.notify();
    }

    fn toggle_regex(&mut self, cx: &mut Context<Self>) {
        self.regex = !self.regex;
        self.replace_feedback = None;
        self.invalidate_cache();
        self.recompute_if_needed(cx);
        cx.notify();
    }

    fn toggle_replace_expanded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_expanded = !self.replace_expanded;
        let target = if self.replace_expanded {
            self.replace_input.read(cx).focus_handle(cx)
        } else {
            self.query_input.read(cx).focus_handle(cx)
        };
        target.focus(window, cx);
        cx.notify();
    }

    fn toggle_file_collapsed(&mut self, file: FileId, cx: &mut Context<Self>) {
        if !self.collapsed_files.remove(&file) {
            self.collapsed_files.insert(file);
        }
        cx.notify();
    }

    fn open_first_match(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first_match) = self
            .results
            .files
            .first()
            .and_then(|group| group.matches.first())
            .cloned()
        else {
            return;
        };
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.open_file_at_range(first_match.file, first_match.byte_range, window, cx);
            });
        });
    }

    fn trigger_replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recompute_if_needed(cx);
        if self.results.error.is_some() || self.results.writable_matches == 0 {
            return;
        }
        let query = self.query_input.read(cx).value().to_string();
        let replacement = self.replace_input.read(cx).value().to_string();
        let options = self.options();
        let shell = self.shell.clone();
        let this = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let outcome = shell
                .update(cx, |shell, cx| {
                    shell.apply_project_replace_all(&query, &replacement, options, window, cx)
                })
                .ok();
            if let Some(result) = outcome {
                let _ = this.update(cx, |panel, cx| {
                    panel.invalidate_cache();
                    panel.recompute_if_needed(cx);
                    match result {
                        Ok(summary) => {
                            panel.replace_feedback = Some(summary);
                        }
                        Err(error) => {
                            panel.replace_feedback = Some(format!("Replace failed: {error}"));
                        }
                    }
                    cx.notify();
                });
            }
        });
    }

    fn on_action_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.focus_active_editor(window, cx);
            });
        });
    }

    fn on_action_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_input_focus(window, cx);
    }

    fn on_action_tab_prev(
        &mut self,
        _: &OutdentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_input_focus(window, cx);
    }

    fn cycle_input_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replace_expanded {
            return;
        }
        let query_focus = self.query_input.read(cx).focus_handle(cx);
        let target = if query_focus.is_focused(window) {
            self.replace_input.read(cx).focus_handle(cx)
        } else {
            query_focus
        };
        target.focus(window, cx);
    }

    fn status_label(&self, query: &str) -> String {
        if self.results.error.is_some() {
            return "Invalid regex".to_owned();
        }
        if query.is_empty() {
            return String::new();
        }
        if self.results.total_matches == 0 {
            "No results".to_owned()
        } else {
            let matches = self.results.total_matches;
            let files = self.results.files.len();
            format!(
                "{matches} {} in {files} {}",
                if matches == 1 { "result" } else { "results" },
                if files == 1 { "file" } else { "files" },
            )
        }
    }
}

impl EventEmitter<PanelEvent> for ProjectSearchPanel {}

impl Focusable for ProjectSearchPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query_input.read(cx).focus_handle(cx)
    }
}

impl BasePanel for ProjectSearchPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectSearchPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProjectSearchPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Search"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for ProjectSearchPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.recompute_if_needed(cx);

        let project_open = self.shared.session.borrow().is_some();
        let query = self.query_input.read(cx).value().to_string();
        let has_error = self.results.error.is_some();
        let has_writable_matches = self.results.writable_matches > 0;
        let regex_error = self.results.error.clone();
        let status_label = self.status_label(&query);

        let theme = cx.theme();
        let muted_fg = theme.muted_foreground;
        let hover_bg = theme.muted;
        let border_color = theme.border;
        let primary = theme.primary;
        let danger = theme.danger;
        let fg = theme.foreground;
        let mono_font = theme.mono_font_family.clone();
        let highlight_style = HighlightStyle {
            color: Some(primary),
            background_color: Some(primary.alpha(0.22)),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };

        let mut search_field = Input::new(&self.query_input)
            .id("project-search-query-input")
            .focus_bordered(false)
            .w_full()
            .shadow_none();
        if has_error {
            search_field = search_field.border_color(danger);
        }

        let controls = div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_1p5()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(border_color)
            .bg(theme.popover)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .w_full()
                    .child(
                        toggle_icon_button(
                            "project-search-toggle-replace",
                            IconName::Replace,
                            "Toggle Replace",
                            self.replace_expanded,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_replace_expanded(window, cx);
                        })),
                    )
                    .child(div().flex_1().min_w(px(160.)).child(search_field))
                    .child(
                        toggle_icon_button(
                            "project-search-case-sensitive",
                            IconName::CaseSensitive,
                            "Match Case",
                            self.case_sensitive,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_case_sensitive(cx))),
                    )
                    .child(
                        toggle_icon_button(
                            "project-search-whole-word",
                            IconName::WholeWord,
                            "Match Whole Word",
                            self.whole_word,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_whole_word(cx))),
                    )
                    .child(
                        toggle_icon_button(
                            "project-search-regex",
                            Icon::default().path("icons/regex.svg"),
                            "Use Regular Expression",
                            self.regex,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_regex(cx))),
                    )
                    .child(
                        div()
                            .id("project-search-status")
                            .test_support()
                            .aria_label(status_label.clone())
                            .flex_none()
                            .px_1p5()
                            .text_sm()
                            .when_some(regex_error.clone(), |this, err| {
                                this.tooltip(move |window, cx| {
                                    Tooltip::new(err.clone()).build(window, cx)
                                })
                            })
                            .child(Label::new(status_label).text_color(if has_error {
                                danger
                            } else if self.results.total_matches == 0 {
                                muted_fg
                            } else {
                                fg
                            })),
                    ),
            )
            .when(self.replace_expanded, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .w_full()
                        .pl(px(34.))
                        .child(
                            div().flex_1().min_w(px(160.)).child(
                                Input::new(&self.replace_input)
                                    .id("project-search-replace-input")
                                    .focus_bordered(false)
                                    .w_full()
                                    .shadow_none(),
                            ),
                        )
                        .child(
                            Button::new("project-search-replace-all")
                                .outline()
                                .small()
                                .label("Replace All")
                                .disabled(!has_writable_matches || has_error)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.trigger_replace_all(window, cx);
                                })),
                        ),
                )
            })
            .when_some(self.replace_feedback.clone(), |this, feedback| {
                this.child(
                    div()
                        .id("project-search-feedback")
                        .test_support()
                        .aria_label(feedback.clone())
                        .text_xs()
                        .text_color(theme.success)
                        .pl(px(34.))
                        .child(feedback),
                )
            });

        let results_body: AnyElement = if !project_open {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted_fg)
                .child("Open or create a project to search across its files.")
                .into_any_element()
        } else if let Some(err) = regex_error {
            div()
                .id("project-search-error")
                .test_support()
                .aria_label(err.clone())
                .p_3()
                .text_sm()
                .text_color(danger)
                .child(format!("Invalid regular expression: {err}"))
                .into_any_element()
        } else if query.is_empty() {
            div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted_fg)
                .child("Type to search across all project files.")
                .into_any_element()
        } else if self.results.files.is_empty() {
            div()
                .id("project-search-empty")
                .test_support()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(muted_fg)
                .child(format!("No matches found for “{query}”."))
                .into_any_element()
        } else {
            let mut rows: Vec<AnyElement> = Vec::new();
            let mut flat_match_ix = 0usize;
            for (file_ix, group) in self.results.files.iter().enumerate() {
                let collapsed = self.collapsed_files.contains(&group.file);
                let file_id = group.file;
                let dir_prefix = group
                    .display_path
                    .rsplit_once('/')
                    .map(|(dir, _)| dir.to_owned())
                    .unwrap_or_default();
                let has_dir = !dir_prefix.is_empty();
                let count_text = group.matches.len().to_string();

                rows.push(
                    div()
                        .id(("project-search-file", file_ix))
                        .test_support()
                        .aria_label(format!(
                            "{} ({} {})",
                            group.display_path,
                            group.matches.len(),
                            if group.matches.len() == 1 {
                                "match"
                            } else {
                                "matches"
                            }
                        ))
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(move |row| row.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_file_collapsed(file_id, cx);
                        }))
                        .child(
                            Icon::new(if collapsed {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .xsmall()
                            .text_color(muted_fg),
                        )
                        .child(Icon::new(IconName::File).xsmall().text_color(muted_fg))
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(fg)
                                .child(group.file_name.clone()),
                        )
                        .when(has_dir, |row| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(dir_prefix),
                            )
                        })
                        .when(!has_dir, |row| row.child(div().flex_1()))
                        .when(group.read_only, |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(theme.muted)
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child("Read-only"),
                            )
                        })
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_full()
                                .bg(theme.muted)
                                .text_xs()
                                .text_color(muted_fg)
                                .child(count_text),
                        )
                        .into_any_element(),
                );

                if !collapsed {
                    for matched in &group.matches {
                        let match_ix = flat_match_ix;
                        flat_match_ix += 1;
                        let file = matched.file;
                        let byte_range = matched.byte_range.clone();
                        let shell = self.shell.clone();
                        let line_label = format!("{}", matched.line);
                        let aria = format!(
                            "{}:{}: {}",
                            group.display_path, matched.line, matched.snippet
                        );

                        let snippet_el: AnyElement = if !matched.highlight_range.is_empty()
                            && matched.highlight_range.end <= matched.snippet.len()
                            && matched
                                .snippet
                                .is_char_boundary(matched.highlight_range.start)
                            && matched
                                .snippet
                                .is_char_boundary(matched.highlight_range.end)
                        {
                            StyledText::new(matched.snippet.clone())
                                .with_highlights([(
                                    matched.highlight_range.clone(),
                                    highlight_style,
                                )])
                                .into_any_element()
                        } else {
                            matched.snippet.clone().into_any_element()
                        };

                        rows.push(
                            div()
                                .id(("project-search-match", match_ix))
                                .test_support()
                                .aria_label(aria)
                                .flex()
                                .items_baseline()
                                .gap_2()
                                .pl_7()
                                .pr_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(move |row| row.bg(hover_bg))
                                .on_click(move |_, window, cx| {
                                    let shell = shell.clone();
                                    let byte_range = byte_range.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.open_file_at_range(file, byte_range, window, cx);
                                        });
                                    });
                                })
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(36.))
                                        .text_right()
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(muted_fg)
                                        .child(line_label),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .font_family(mono_font.clone())
                                        .text_xs()
                                        .text_color(fg)
                                        .child(snippet_el),
                                )
                                .into_any_element(),
                        );
                    }
                }
            }

            div()
                .id("project-search-results")
                .test_support()
                .flex_1()
                .min_h_0()
                .w_full()
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("project-search-results-scroll")
                        .size_full()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .px_1()
                        .py_1()
                        .children(rows)
                        .smooth_scroll(&self.scroll),
                )
                .vertical_scrollbar(self.scroll.scroll_handle())
                .into_any_element()
        };

        div()
            .id("project-search-panel")
            .test_support()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .key_context(PROJECT_SEARCH_CONTEXT)
            .on_action(cx.listener(Self::on_action_escape))
            .on_action(cx.listener(Self::on_action_tab))
            .on_action(cx.listener(Self::on_action_tab_prev))
            .child(controls)
            .child(results_body)
            .into_any_element()
    }
}
