use std::ops::Range;

use gpui_kit::{
    App, AppContext as _, Context, Empty, Entity, EntityInputHandler as _, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled, Subscription, WeakEntity, Window,
    base::{
        Disableable, TestSupportExt,
        input::{
            Enter, Escape, IndentInline, OutdentInline, RangeDecoration, RangeDecorationCollection,
            RangeDecorationStyle, Replace, RopeExt as _, Search,
        },
    },
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        input::{EditorState, Input, InputEvent, InputState},
        label::Label,
        tooltip::Tooltip,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};
use regex::{Regex, RegexBuilder};

use crate::ui::buttons::toggle_icon_button;

const SEARCH_BAR_CONTEXT: &str = "AlchitrySearchBar";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SearchResult {
    ranges: Vec<Range<usize>>,
    error: Option<String>,
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_whole_word_match(text: &str, range: &Range<usize>) -> bool {
    let before_ok = text[..range.start]
        .chars()
        .next_back()
        .is_none_or(|ch| !is_word_char(ch));
    let after_ok = text[range.end..]
        .chars()
        .next()
        .is_none_or(|ch| !is_word_char(ch));
    before_ok && after_ok
}

fn compile_search_regex(
    query: &str,
    case_sensitive: bool,
    regex_mode: bool,
) -> Result<Option<Regex>, String> {
    if query.is_empty() {
        return Ok(None);
    }
    let pattern = if regex_mode {
        query.to_owned()
    } else {
        regex::escape(query)
    };
    RegexBuilder::new(&pattern)
        .case_insensitive(!case_sensitive)
        .multi_line(regex_mode)
        .build()
        .map(Some)
        .map_err(|error| error.to_string())
}

fn compute_matches(
    text: &str,
    query: &str,
    case_sensitive: bool,
    whole_word: bool,
    regex_mode: bool,
) -> SearchResult {
    let regex = match compile_search_regex(query, case_sensitive, regex_mode) {
        Ok(Some(regex)) => regex,
        Ok(None) => return SearchResult::default(),
        Err(error) => {
            return SearchResult {
                ranges: Vec::new(),
                error: Some(error),
            };
        }
    };
    let ranges = regex
        .find_iter(text)
        .map(|matched| matched.range())
        .filter(|range| !whole_word || is_whole_word_match(text, range))
        .collect();
    SearchResult {
        ranges,
        error: None,
    }
}

fn replacement_for_match(
    text: &str,
    range: &Range<usize>,
    regex: &Regex,
    replacement: &str,
    regex_mode: bool,
) -> String {
    if !regex_mode {
        return replacement.to_owned();
    }
    let captures = regex
        .captures_at(text, range.start)
        .filter(|caps| {
            caps.get(0)
                .is_some_and(|matched| matched.start() == range.start && matched.end() == range.end)
        })
        .or_else(|| regex.captures(&text[range.clone()]));
    captures
        .map(|caps| {
            let mut out = String::new();
            caps.expand(replacement, &mut out);
            out
        })
        .unwrap_or_else(|| replacement.to_owned())
}

/// Reusable editor find-and-replace bar with Case Sensitive, Match Whole Word,
/// and Regular Expression toggles.
pub(crate) struct EditorSearchBar {
    editor: WeakEntity<EditorState>,
    search_input: Entity<InputState>,
    replace_input: Entity<InputState>,
    decorations: RangeDecorationCollection,
    open: bool,
    replace_mode: bool,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    matches: Vec<Range<usize>>,
    current_match: usize,
    regex_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl EditorSearchBar {
    pub(crate) fn new(
        editor: &Entity<EditorState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find"));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace"));
        let decorations = editor.update(cx, |state, cx| {
            state.create_range_decorations_collection(Vec::new(), cx)
        });
        let editor_weak = editor.downgrade();

        cx.new(|cx| {
            let search_sub = cx.subscribe(
                &search_input,
                |this: &mut Self, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) && this.open {
                        this.recompute_matches(true, cx);
                    }
                },
            );
            let editor_sub = cx.subscribe(editor, |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.open {
                    this.recompute_matches(false, cx);
                }
            });

            Self {
                editor: editor_weak,
                search_input,
                replace_input,
                decorations,
                open: false,
                replace_mode: false,
                case_sensitive: false,
                whole_word: false,
                regex: false,
                matches: Vec::new(),
                current_match: 0,
                regex_error: None,
                _subscriptions: vec![search_sub, editor_sub],
            }
        })
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub(crate) fn replace_mode(&self) -> bool {
        self.replace_mode
    }

    #[cfg(test)]
    pub(crate) fn query(&self, cx: &App) -> gpui_kit::SharedString {
        self.search_input.read(cx).value()
    }

    #[cfg(test)]
    pub(crate) fn match_count(&self) -> usize {
        self.matches.len()
    }

    #[cfg(test)]
    pub(crate) fn current_match_index(&self) -> usize {
        self.current_match
    }

    #[cfg(test)]
    pub(crate) fn is_case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    #[cfg(test)]
    pub(crate) fn is_whole_word(&self) -> bool {
        self.whole_word
    }

    #[cfg(test)]
    pub(crate) fn is_regex(&self) -> bool {
        self.regex
    }

    #[cfg(test)]
    pub(crate) fn regex_error(&self) -> Option<&str> {
        self.regex_error.as_deref()
    }

    fn replaceable(&self, cx: &App) -> bool {
        self.editor
            .read_with(cx, |editor, _| editor.is_replaceable())
            .unwrap_or(false)
    }

    pub(crate) fn open(&mut self, replace_mode: bool, window: &mut Window, cx: &mut Context<Self>) {
        let was_open = self.open;
        let allow_replace = self.replaceable(cx);
        self.open = true;
        self.replace_mode = replace_mode && allow_replace;

        let selected_text = self
            .editor
            .read_with(cx, |editor, cx| {
                if !was_open || editor.focus_handle(cx).is_focused(window) {
                    editor.selected_text().to_string()
                } else {
                    String::new()
                }
            })
            .unwrap_or_default();
        let mut has_query = !selected_text.is_empty();
        self.search_input.update(cx, |input, cx| {
            if !selected_text.is_empty() {
                input.set_value(selected_text, window, cx);
            }
            has_query = has_query || !input.value().is_empty();
        });
        if self.replace_mode && (was_open || has_query) {
            self.replace_input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        } else {
            self.search_input.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        }
        self.recompute_matches(true, cx);
    }

    pub(crate) fn close(
        &mut self,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.matches.clear();
        self.current_match = 0;
        self.regex_error = None;
        self.decorations.clear(cx);
        if focus_editor {
            let _ = self.editor.update(cx, |editor, cx| {
                editor.focus(window, cx);
            });
        }
        cx.notify();
        true
    }

    pub(crate) fn toggle_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.case_sensitive = !self.case_sensitive;
        self.recompute_matches(true, cx);
    }

    pub(crate) fn toggle_whole_word(&mut self, cx: &mut Context<Self>) {
        self.whole_word = !self.whole_word;
        self.recompute_matches(true, cx);
    }

    pub(crate) fn toggle_regex(&mut self, cx: &mut Context<Self>) {
        self.regex = !self.regex;
        self.recompute_matches(true, cx);
    }

    pub(crate) fn toggle_replace_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            self.replace_mode = false;
            cx.notify();
            return;
        }
        self.replace_mode = !self.replace_mode;
        let focus_handle = if self.replace_mode {
            self.replace_input.read(cx).focus_handle(cx)
        } else {
            self.search_input.read(cx).focus_handle(cx)
        };
        focus_handle.focus(window, cx);
        cx.notify();
    }

    pub(crate) fn next_match(&mut self, cx: &mut Context<Self>) {
        if self.matches.is_empty() {
            return;
        }
        self.current_match = (self.current_match + 1) % self.matches.len();
        self.reveal_current_match(cx);
        self.apply_decorations(cx);
        cx.notify();
    }

    pub(crate) fn prev_match(&mut self, cx: &mut Context<Self>) {
        if self.matches.is_empty() {
            return;
        }
        self.current_match = if self.current_match == 0 {
            self.matches.len() - 1
        } else {
            self.current_match - 1
        };
        self.reveal_current_match(cx);
        self.apply_decorations(cx);
        cx.notify();
    }

    pub(crate) fn replace_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) || self.matches.is_empty() {
            return;
        }
        let query = self.search_input.read(cx).value().to_string();
        let Ok(Some(regex)) = compile_search_regex(&query, self.case_sensitive, self.regex) else {
            return;
        };
        let replacement = self.replace_input.read(cx).value().to_string();
        let Some(range) = self.matches.get(self.current_match).cloned() else {
            return;
        };
        let regex_mode = self.regex;
        let mut replaced_end = None;
        let _ = self.editor.update(cx, |editor, cx| {
            let text = editor.value().to_string();
            if range.end > text.len() {
                return;
            }
            let expanded = replacement_for_match(&text, &range, &regex, &replacement, regex_mode);
            let rope = editor.text().clone();
            let range_utf16 =
                rope.offset_to_offset_utf16(range.start)..rope.offset_to_offset_utf16(range.end);
            editor.replace_text_in_range(Some(range_utf16), &expanded, window, cx);
            replaced_end = Some(range.start + expanded.len());
        });
        self.recompute_matches(false, cx);
        if !self.matches.is_empty() {
            if let Some(after_replace) = replaced_end {
                self.current_match = self
                    .matches
                    .iter()
                    .position(|matched| matched.start >= after_replace)
                    .unwrap_or(0);
            } else {
                self.current_match %= self.matches.len();
            }
            self.reveal_current_match(cx);
            self.apply_decorations(cx);
        }
        cx.notify();
    }

    pub(crate) fn replace_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) || self.matches.is_empty() {
            return;
        }
        let query = self.search_input.read(cx).value().to_string();
        let Ok(Some(regex)) = compile_search_regex(&query, self.case_sensitive, self.regex) else {
            return;
        };
        let replacement = self.replace_input.read(cx).value().to_string();
        let ranges = self.matches.clone();
        let regex_mode = self.regex;
        let _ = self.editor.update(cx, |editor, cx| {
            let mut text = editor.value().to_string();
            for range in ranges.iter().rev() {
                if range.end <= text.len() {
                    let expanded =
                        replacement_for_match(&text, range, &regex, &replacement, regex_mode);
                    text.replace_range(range.clone(), &expanded);
                }
            }
            editor.replace_all(text, window, cx);
        });
        self.recompute_matches(false, cx);
    }

    fn recompute_matches(&mut self, anchor_to_cursor: bool, cx: &mut Context<Self>) {
        let query = self.search_input.read(cx).value().to_string();
        let Ok((text, anchor)) = self.editor.read_with(cx, |editor, _| {
            (editor.value().to_string(), editor.cursor())
        }) else {
            return;
        };

        let result = compute_matches(
            &text,
            &query,
            self.case_sensitive,
            self.whole_word,
            self.regex,
        );
        self.matches = result.ranges;
        self.regex_error = result.error;

        if self.matches.is_empty() {
            self.current_match = 0;
        } else if anchor_to_cursor {
            self.current_match = self
                .matches
                .iter()
                .position(|range| range.start >= anchor)
                .unwrap_or(0);
        } else if self.current_match >= self.matches.len() {
            self.current_match = self.matches.len() - 1;
        }

        self.apply_decorations(cx);
        cx.notify();
    }

    fn reveal_current_match(&self, cx: &mut App) {
        let Some(range) = self.matches.get(self.current_match).cloned() else {
            return;
        };
        let _ = self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range, cx);
        });
    }

    fn apply_decorations(&self, cx: &mut App) {
        if !self.open || self.matches.is_empty() {
            self.decorations.clear(cx);
            return;
        }
        let theme = cx.theme();
        let inactive_color = theme.primary.alpha(0.24);
        let active_color = theme.primary.alpha(0.55);
        let decorations = self
            .matches
            .iter()
            .enumerate()
            .filter(|(_, range)| !range.is_empty())
            .map(|(index, range)| {
                let color = if index == self.current_match {
                    active_color
                } else {
                    inactive_color
                };
                RangeDecoration::new(range.clone())
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        self.decorations.set(decorations, cx);
    }

    fn match_label(&self, cx: &App) -> String {
        if self.regex_error.is_some() {
            return "Invalid regex".to_owned();
        }
        if self.search_input.read(cx).value().is_empty() {
            return String::new();
        }
        if self.matches.is_empty() {
            "No results".to_owned()
        } else {
            format!("{}/{}", self.current_match + 1, self.matches.len())
        }
    }

    fn on_action_search(&mut self, _: &Search, window: &mut Window, cx: &mut Context<Self>) {
        self.open(false, window, cx);
    }

    fn on_action_replace(&mut self, _: &Replace, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replaceable(cx) {
            self.replace_mode = false;
            cx.notify();
            return;
        }
        self.replace_mode = true;
        self.replace_input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn on_action_enter(&mut self, action: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            self.prev_match(cx);
        } else {
            self.next_match(cx);
        }
    }

    fn on_action_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.close(true, window, cx);
    }

    fn on_action_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_focus(window, cx);
    }

    fn on_action_tab_prev(
        &mut self,
        _: &OutdentInline,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_focus(window, cx);
    }

    fn cycle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.replace_mode || !self.replaceable(cx) {
            return;
        }
        let search_focus = self.search_input.read(cx).focus_handle(cx);
        let target = if search_focus.is_focused(window) {
            self.replace_input.read(cx).focus_handle(cx)
        } else {
            search_focus
        };
        target.focus(window, cx);
    }
}

impl Focusable for EditorSearchBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_input.read(cx).focus_handle(cx)
    }
}

impl Render for EditorSearchBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return Empty.into_any_element();
        }

        let has_matches = !self.matches.is_empty();
        let has_error = self.regex_error.is_some();
        let allow_replace = self.replaceable(cx);
        if !allow_replace {
            self.replace_mode = false;
        }

        let label = self.match_label(cx);
        let regex_error = self.regex_error.clone();
        let mut search_field = Input::new(&self.search_input)
            .id("search-query-input")
            .focus_bordered(false)
            .w_full()
            .shadow_none();
        if has_error {
            search_field = search_field.border_color(cx.theme().danger);
        }

        div()
            .id("search-panel")
            .test_support()
            .occlude()
            .track_focus(&self.focus_handle(cx))
            .key_context(SEARCH_BAR_CONTEXT)
            .on_action(cx.listener(Self::on_action_search))
            .on_action(cx.listener(Self::on_action_replace))
            .on_action(cx.listener(Self::on_action_enter))
            .on_action(cx.listener(Self::on_action_escape))
            .on_action(cx.listener(Self::on_action_tab))
            .on_action(cx.listener(Self::on_action_tab_prev))
            .font_family(cx.theme().font_family.clone())
            .flex()
            .flex_row()
            .items_start()
            .w_full()
            .py_2()
            .px_3()
            .gap_1p5()
            .bg(cx.theme().popover)
            .border_b_1()
            .border_color(cx.theme().border)
            .when(allow_replace, |this| {
                this.child(
                    div().h_8().flex().items_center().flex_shrink_0().child(
                        toggle_icon_button(
                            "search-replace-mode",
                            IconName::Replace,
                            "Toggle Replace",
                            self.replace_mode,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_replace_mode(window, cx);
                        })),
                    ),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.))
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .h_8()
                            .flex()
                            .items_center()
                            .w_full()
                            .child(search_field),
                    )
                    .when(self.replace_mode && allow_replace, |this| {
                        this.child(
                            div().h_8().flex().items_center().w_full().child(
                                Input::new(&self.replace_input)
                                    .id("search-replace-input")
                                    .focus_bordered(false)
                                    .w_full()
                                    .shadow_none(),
                            ),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(
                        div()
                            .h_8()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                toggle_icon_button(
                                    "search-case-sensitive",
                                    IconName::CaseSensitive,
                                    "Match Case",
                                    self.case_sensitive,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.toggle_case_sensitive(cx);
                                    },
                                )),
                            )
                            .child(
                                toggle_icon_button(
                                    "search-whole-word",
                                    IconName::WholeWord,
                                    "Match Whole Word",
                                    self.whole_word,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.toggle_whole_word(cx);
                                    },
                                )),
                            )
                            .child(
                                toggle_icon_button(
                                    "search-regex",
                                    Icon::default().path("alchitry/icons/regex.svg"),
                                    "Use Regular Expression",
                                    self.regex,
                                    cx,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_regex(cx))),
                            )
                            .child(
                                Button::new("search-prev")
                                    .ghost()
                                    .size_7()
                                    .p_0()
                                    .icon(IconName::ChevronLeft)
                                    .tooltip("Previous Match")
                                    .disabled(!has_matches)
                                    .on_click(cx.listener(|this, _, _, cx| this.prev_match(cx))),
                            )
                            .child(
                                Button::new("search-next")
                                    .ghost()
                                    .size_7()
                                    .p_0()
                                    .icon(IconName::ChevronRight)
                                    .tooltip("Next Match")
                                    .disabled(!has_matches)
                                    .on_click(cx.listener(|this, _, _, cx| this.next_match(cx))),
                            )
                            .child(
                                div()
                                    .id("search-match-count")
                                    .test_support()
                                    .min_w(px(72.))
                                    .px_1()
                                    .text_sm()
                                    .when_some(regex_error, |this, err| {
                                        this.tooltip(move |window, cx| {
                                            Tooltip::new(err.clone()).build(window, cx)
                                        })
                                    })
                                    .child(Label::new(label).text_color(if has_error {
                                        cx.theme().danger
                                    } else if !has_matches {
                                        cx.theme().muted_foreground
                                    } else {
                                        cx.theme().foreground
                                    })),
                            )
                            .child(
                                Button::new("search-close")
                                    .ghost()
                                    .size_7()
                                    .p_0()
                                    .icon(IconName::Close)
                                    .tooltip("Close")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close(true, window, cx);
                                    })),
                            ),
                    )
                    .when(self.replace_mode && allow_replace, |this| {
                        this.child(
                            div()
                                .h_8()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    Button::new("search-replace-one")
                                        .outline()
                                        .small()
                                        .label("Replace")
                                        .disabled(!has_matches)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.replace_current(window, cx);
                                        })),
                                )
                                .child(
                                    Button::new("search-replace-all")
                                        .outline()
                                        .small()
                                        .label("Replace All")
                                        .disabled(!has_matches)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.replace_all(window, cx);
                                        })),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{compile_search_regex, compute_matches, replacement_for_match};

    #[test]
    fn literal_case_and_whole_word_matching() {
        let text = "sig sig_a SIG sig\n";
        let insensitive = compute_matches(text, "sig", false, false, false);
        assert_eq!(insensitive.ranges.len(), 4);
        assert!(insensitive.error.is_none());

        let sensitive = compute_matches(text, "sig", true, false, false);
        assert_eq!(sensitive.ranges.len(), 3);

        let whole_word = compute_matches(text, "sig", false, true, false);
        assert_eq!(whole_word.ranges.len(), 3);

        let both = compute_matches(text, "sig", true, true, false);
        assert_eq!(both.ranges.len(), 2);
    }

    #[test]
    fn regex_matching_supports_patterns_whole_word_and_errors() {
        let text = "led[0] = 8hAA; led_out = 8h10; led[7] = 8hFF;";
        let matches = compute_matches(text, r"led\[\d+\]", false, false, true);
        assert_eq!(matches.ranges.len(), 2);
        assert_eq!(&text[matches.ranges[0].clone()], "led[0]");
        assert_eq!(&text[matches.ranges[1].clone()], "led[7]");

        let hex = compute_matches(text, r"8h[0-9A-F]{2}", true, true, true);
        assert_eq!(hex.ranges.len(), 3);

        let invalid = compute_matches(text, r"[unclosed", false, false, true);
        assert!(invalid.ranges.is_empty());
        assert!(invalid.error.is_some());
    }

    #[test]
    fn regex_replacement_expands_capture_groups() {
        let text = "sig foo_1 = bar_2;";
        let regex = compile_search_regex(r"(\w+)_(\d+)", false, true)
            .unwrap()
            .unwrap();
        let range = 4..9; // "foo_1"
        assert_eq!(
            replacement_for_match(text, &range, &regex, "$2:$1", true),
            "1:foo"
        );
        assert_eq!(
            replacement_for_match(text, &range, &regex, "$2:$1", false),
            "$2:$1"
        );
    }
}
