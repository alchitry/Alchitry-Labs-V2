use std::{collections::HashSet, ops::Range, path::PathBuf};

use alchitry_diagnostics::FileId;
use alchitry_project::{FileRole, Language};
use gpui_kit::{
    base::{
        StyledExt, TestSupportExt,
        input::{Enter, Escape},
    },
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        input::{Input, InputEvent, InputState},
        kbd::Kbd,
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::search::{file_display_name, format_project_relative_path},
    ui::{SmoothScrollExt, SmoothScrollHandle},
    workspace::{
        SharedWorkspace, WorkspaceShell,
        actions::WORKSPACE_CONTEXT,
        shortcuts::{SHORTCUTS, ShortcutSpec, effective_keystrokes},
    },
};

const COMMAND_PALETTE_CONTEXT: &str = "AlchitryCommandPalette";
const NEG_INF: i32 = i32::MIN / 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaletteMode {
    QuickOpen,
    Commands,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FuzzyMatch {
    pub(crate) score: i32,
    pub(crate) matched_ranges: Vec<Range<usize>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileFuzzyMatch {
    pub(crate) score: i32,
    pub(crate) name_highlights: Vec<Range<usize>>,
    pub(crate) dir_highlights: Vec<Range<usize>>,
}

#[derive(Clone, Debug)]
enum PaletteItem {
    File {
        id: FileId,
        file_name: String,
        directory: String,
        relative_path: String,
        role_badge: &'static str,
        read_only: bool,
        dirty: bool,
        name_highlights: Vec<Range<usize>>,
        dir_highlights: Vec<Range<usize>>,
    },
    Command {
        id: &'static str,
        label: &'static str,
        category: &'static str,
        label_highlights: Vec<Range<usize>>,
        keystrokes: Vec<Keystroke>,
    },
}

fn lower_char(ch: char) -> char {
    if ch.is_ascii() {
        ch.to_ascii_lowercase()
    } else {
        ch.to_lowercase().next().unwrap_or(ch)
    }
}

fn is_separator(ch: char) -> bool {
    matches!(ch, '/' | '\\' | '_' | '-' | '.' | ' ' | ':')
}

fn is_word_boundary(chars: &[(usize, char)], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = chars[idx - 1].1;
    let curr = chars[idx].1;
    is_separator(prev) || (prev.is_lowercase() && curr.is_uppercase())
}

fn merge_byte_ranges(indices: &[usize], chars: &[(usize, char)]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for &char_idx in indices {
        let (byte_start, ch) = chars[char_idx];
        let byte_end = byte_start + ch.len_utf8();
        if let Some(last) = ranges.last_mut()
            && last.end == byte_start
        {
            last.end = byte_end;
        } else {
            ranges.push(byte_start..byte_end);
        }
    }
    ranges
}

/// Exact dynamic-programming fuzzy subsequence matcher with boundary,
/// consecutive-run, and exact-prefix scoring.
pub(crate) fn fuzzy_match(query: &str, candidate: &str) -> Option<FuzzyMatch> {
    let query = query.trim();
    if query.is_empty() {
        return Some(FuzzyMatch {
            score: 0,
            matched_ranges: Vec::new(),
        });
    }

    let q_chars: Vec<char> = query.chars().collect();
    let q_lower: Vec<char> = q_chars.iter().copied().map(lower_char).collect();
    let t_chars: Vec<(usize, char)> = candidate.char_indices().collect();
    let m = q_chars.len();
    let n = t_chars.len();
    if m > n {
        return None;
    }

    let t_lower: Vec<char> = t_chars.iter().map(|&(_, ch)| lower_char(ch)).collect();

    // Quick subsequence check before allocating DP tables.
    let mut qi = 0;
    for &tc in &t_lower {
        if tc == q_lower[qi] {
            qi += 1;
            if qi == m {
                break;
            }
        }
    }
    if qi < m {
        return None;
    }

    let boundaries: Vec<bool> = (0..n).map(|j| is_word_boundary(&t_chars, j)).collect();

    // dp_match[i][j] = best score matching q[0..=i] with q[i] at t[j]
    // dp_best[i][j]  = best score matching q[0..=i] using t[0..=j]
    // prev_pos[i][j] = previous matched target index for backtracking
    let mut dp_match = vec![vec![NEG_INF; n]; m];
    let mut dp_best = vec![vec![NEG_INF; n]; m];
    let mut best_pos = vec![vec![0usize; n]; m];
    let mut prev_pos = vec![vec![0usize; n]; m];

    for j in 0..n {
        if t_lower[j] == q_lower[0] {
            let mut score = 10;
            if t_chars[j].1 == q_chars[0] {
                score += 1;
            }
            if j == 0 {
                score += 20;
            } else if boundaries[j] {
                score += 16;
            } else {
                score -= (j as i32).min(12);
            }
            dp_match[0][j] = score;
        }
        if j == 0 || dp_match[0][j] > dp_best[0][j - 1] {
            dp_best[0][j] = dp_match[0][j];
            best_pos[0][j] = j;
        } else {
            dp_best[0][j] = dp_best[0][j - 1];
            best_pos[0][j] = best_pos[0][j - 1];
        }
    }

    for i in 1..m {
        for j in i..n {
            if t_lower[j] == q_lower[i] {
                let mut base = 10;
                if t_chars[j].1 == q_chars[i] {
                    base += 1;
                }
                if boundaries[j] {
                    base += 16;
                }

                // Option 1: consecutive match at j - 1
                let consecutive = if dp_match[i - 1][j - 1] > NEG_INF / 2 {
                    dp_match[i - 1][j - 1] + base + 22
                } else {
                    NEG_INF
                };

                // Option 2: best earlier match before j - 1 with gap penalty
                let non_consecutive = if dp_best[i - 1][j - 1] > NEG_INF / 2 {
                    let prev_j = best_pos[i - 1][j - 1];
                    let gap = (j - prev_j - 1) as i32;
                    dp_best[i - 1][j - 1] + base - 2 * gap.min(8)
                } else {
                    NEG_INF
                };

                if consecutive >= non_consecutive {
                    dp_match[i][j] = consecutive;
                    prev_pos[i][j] = j - 1;
                } else {
                    dp_match[i][j] = non_consecutive;
                    prev_pos[i][j] = best_pos[i - 1][j - 1];
                }
            }

            if j == i || dp_match[i][j] > dp_best[i][j - 1] {
                dp_best[i][j] = dp_match[i][j];
                best_pos[i][j] = j;
            } else {
                dp_best[i][j] = dp_best[i][j - 1];
                best_pos[i][j] = best_pos[i][j - 1];
            }
        }
    }

    let raw_score = dp_best[m - 1][n - 1];
    if raw_score <= NEG_INF / 2 {
        return None;
    }

    let mut matched_indices = vec![0usize; m];
    let mut pos = best_pos[m - 1][n - 1];
    for i in (0..m).rev() {
        matched_indices[i] = pos;
        if i > 0 {
            pos = prev_pos[i][pos];
        }
    }

    let mut score = raw_score - (n as i32);
    if m == n {
        score += 40;
    }
    Some(FuzzyMatch {
        score,
        matched_ranges: merge_byte_ranges(&matched_indices, &t_chars),
    })
}

pub(crate) fn fuzzy_match_file(
    query: &str,
    file_name: &str,
    relative_path: &str,
) -> Option<FileFuzzyMatch> {
    let query = query.trim();
    if query.is_empty() {
        return Some(FileFuzzyMatch {
            score: 0,
            name_highlights: Vec::new(),
            dir_highlights: Vec::new(),
        });
    }

    let name_match = fuzzy_match(query, file_name);
    let path_match = fuzzy_match(query, relative_path);

    let (dir_len, name_offset) = match relative_path.rsplit_once('/') {
        Some((dir, _)) => (dir.len(), dir.len() + 1),
        None => (0, 0),
    };

    if let Some(nm) = name_match {
        // Direct filename match always takes priority over matching across directory segments.
        let path_bonus = path_match.map_or(0, |pm| pm.score / 8);
        return Some(FileFuzzyMatch {
            score: nm.score + 80 + path_bonus,
            name_highlights: nm.matched_ranges,
            dir_highlights: Vec::new(),
        });
    }

    let pm = path_match?;
    let mut dir_highlights = Vec::new();
    let mut name_highlights = Vec::new();
    for range in pm.matched_ranges {
        if range.start < dir_len {
            let end = range.end.min(dir_len);
            if end > range.start {
                dir_highlights.push(range.start..end);
            }
        }
        if range.end > name_offset {
            let start = range.start.max(name_offset) - name_offset;
            let end = (range.end - name_offset).min(file_name.len());
            if end > start {
                name_highlights.push(start..end);
            }
        }
    }

    Some(FileFuzzyMatch {
        score: pm.score,
        name_highlights,
        dir_highlights,
    })
}

fn role_badge_label(role: FileRole, language: Language) -> &'static str {
    if language.is_constraint() && role == FileRole::Source {
        return "Constraint";
    }
    match role {
        FileRole::Source => "Source",
        FileRole::Test => "Testbench",
        FileRole::Extern => "External",
        FileRole::Library => "Component",
        FileRole::IpStub => "IP Stub",
        FileRole::IpCore => "IP Core",
        FileRole::Primitive => "Primitive",
    }
}

pub(crate) fn workspace_command_specs() -> impl Iterator<Item = &'static ShortcutSpec> {
    SHORTCUTS.iter().filter(|spec| {
        spec.contexts.contains(&WORKSPACE_CONTEXT) && spec.id != "workspace.command_palette"
    })
}

pub(crate) fn parse_palette_input(raw: &str) -> (PaletteMode, &str) {
    let trimmed = raw.trim_start();
    if let Some(rest) = trimmed.strip_prefix('>') {
        (PaletteMode::Commands, rest.trim())
    } else {
        (PaletteMode::QuickOpen, trimmed.trim())
    }
}

pub(crate) struct CommandPalette {
    open: bool,
    query_input: Entity<InputState>,
    scroll: SmoothScrollHandle,
    selected_index: usize,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    previous_focus: Option<FocusHandle>,
    _subscription: Subscription,
}

impl CommandPalette {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search project files… (type > for commands)")
        });
        let subscription = cx.subscribe(
            &query_input,
            |this: &mut Self, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && this.open {
                    this.selected_index = 0;
                    this.scroll.reset_to_origin();
                    cx.notify();
                }
            },
        );
        Self {
            open: false,
            query_input,
            scroll: SmoothScrollHandle::default(),
            selected_index: 0,
            shared,
            shell,
            previous_focus: None,
            _subscription: subscription,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub(crate) fn mode(&self, cx: &App) -> PaletteMode {
        let raw = self.query_input.read(cx).value();
        parse_palette_input(raw.as_ref()).0
    }

    #[cfg(test)]
    pub(crate) fn selected_index(&self) -> usize {
        self.selected_index
    }

    #[cfg(test)]
    pub(crate) fn query(&self, cx: &App) -> SharedString {
        self.query_input.read(cx).value()
    }

    pub(crate) fn open_mode(
        &mut self,
        mode: PaletteMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            self.previous_focus = window.focused(cx);
        }
        self.open = true;
        self.selected_index = 0;
        self.scroll.reset_to_origin();
        let initial = match mode {
            PaletteMode::QuickOpen => "",
            PaletteMode::Commands => ">",
        };
        self.query_input.update(cx, |input, cx| {
            input.set_value(initial, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    pub(crate) fn close(
        &mut self,
        restore_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            return;
        }
        self.open = false;
        self.selected_index = 0;
        let previous = self.previous_focus.take();
        if restore_focus {
            if let Some(handle) = previous {
                handle.focus(window, cx);
            } else {
                let shell = self.shell.clone();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.focus_active_editor(window, cx);
                    });
                });
            }
        }
        cx.notify();
    }

    fn switch_mode(&mut self, mode: PaletteMode, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.query_input.read(cx).value().to_string();
        let (_, query) = parse_palette_input(&current);
        let next_value = match mode {
            PaletteMode::QuickOpen => query.to_owned(),
            PaletteMode::Commands => format!(">{query}"),
        };
        self.selected_index = 0;
        self.scroll.reset_to_origin();
        self.query_input.update(cx, |input, cx| {
            input.set_value(next_value, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn compute_items(&self, cx: &App) -> (PaletteMode, Vec<PaletteItem>) {
        let raw = self.query_input.read(cx).value().to_string();
        let (mode, query) = parse_palette_input(&raw);

        match mode {
            PaletteMode::QuickOpen => {
                let project_root = self
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .and_then(|session| session.info.path.parent().map(PathBuf::from));
                let active_file = *self.shared.active_file.borrow();
                let open_files: HashSet<FileId> = self
                    .shell
                    .read_with(cx, |shell, cx| {
                        shell
                            .editor_panels
                            .iter()
                            .map(|entry| entry.panel.read(cx).file)
                            .collect()
                    })
                    .unwrap_or_default();

                let documents = self.shared.documents.borrow();
                let mut scored: Vec<(i32, bool, bool, bool, String, PaletteItem)> = Vec::new();
                for doc in documents.iter() {
                    let file_name = file_display_name(&doc.path);
                    let relative_path =
                        format_project_relative_path(&doc.path, project_root.as_deref());
                    let Some(matched) = fuzzy_match_file(query, &file_name, &relative_path) else {
                        continue;
                    };
                    let directory = relative_path
                        .rsplit_once('/')
                        .map(|(dir, _)| dir.to_owned())
                        .unwrap_or_default();
                    let is_active = active_file == Some(doc.id);
                    let is_open = open_files.contains(&doc.id);
                    let score = matched.score
                        + if doc.read_only { -12 } else { 8 }
                        + if is_open { 4 } else { 0 };
                    scored.push((
                        score,
                        doc.read_only,
                        !is_active,
                        !is_open,
                        relative_path.clone(),
                        PaletteItem::File {
                            id: doc.id,
                            file_name,
                            directory,
                            relative_path,
                            role_badge: role_badge_label(doc.role, doc.language),
                            read_only: doc.read_only,
                            dirty: doc.dirty,
                            name_highlights: matched.name_highlights,
                            dir_highlights: matched.dir_highlights,
                        },
                    ));
                }

                if query.is_empty() {
                    scored.sort_by(|a, b| {
                        a.1.cmp(&b.1)
                            .then_with(|| a.2.cmp(&b.2))
                            .then_with(|| a.3.cmp(&b.3))
                            .then_with(|| a.4.cmp(&b.4))
                    });
                } else {
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.4.cmp(&b.4)));
                }

                let items = scored.into_iter().map(|entry| entry.5).collect();
                (mode, items)
            }
            PaletteMode::Commands => {
                let os = cx.platform_info().os;
                let (keymap, overrides) = self
                    .shell
                    .read_with(cx, |shell, _| {
                        let settings = shell.settings_store.settings();
                        (settings.keymap, settings.shortcuts.clone())
                    })
                    .unwrap_or_default();

                let mut scored: Vec<(i32, usize, PaletteItem)> = Vec::new();
                for (order, spec) in workspace_command_specs().enumerate() {
                    let label_match = fuzzy_match(query, spec.label);
                    let category_text = format!("{} {}", spec.category.title(), spec.label);
                    let combined_match = if label_match.is_none() {
                        fuzzy_match(query, &category_text)
                    } else {
                        None
                    };
                    let (score, label_highlights) = match (label_match, combined_match) {
                        (Some(lm), _) => (lm.score + 30, lm.matched_ranges),
                        (None, Some(cm)) => (cm.score, Vec::new()),
                        (None, None) => continue,
                    };
                    let keystrokes = effective_keystrokes(spec, keymap, &overrides, os);
                    scored.push((
                        score,
                        order,
                        PaletteItem::Command {
                            id: spec.id,
                            label: spec.label,
                            category: spec.category.title(),
                            label_highlights,
                            keystrokes,
                        },
                    ));
                }

                if query.is_empty() {
                    scored.sort_by_key(|entry| entry.1);
                } else {
                    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                }

                let items = scored.into_iter().map(|entry| entry.2).collect();
                (mode, items)
            }
        }
    }

    fn select_prev(&mut self, cx: &mut Context<Self>) {
        let (_, items) = self.compute_items(cx);
        if items.is_empty() {
            self.selected_index = 0;
            return;
        }
        self.selected_index = if self.selected_index == 0 {
            items.len() - 1
        } else {
            self.selected_index - 1
        };
        self.scroll
            .scroll_handle()
            .scroll_to_item(self.selected_index);
        cx.notify();
    }

    fn select_next(&mut self, cx: &mut Context<Self>) {
        let (_, items) = self.compute_items(cx);
        if items.is_empty() {
            self.selected_index = 0;
            return;
        }
        self.selected_index = (self.selected_index + 1) % items.len();
        self.scroll
            .scroll_handle()
            .scroll_to_item(self.selected_index);
        cx.notify();
    }

    fn activate_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let (_, items) = self.compute_items(cx);
        let Some(item) = items.get(index).cloned() else {
            return;
        };

        match item {
            PaletteItem::File { id, .. } => {
                self.close(false, window, cx);
                let shell = self.shell.clone();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.open_file(id, window, cx);
                    });
                });
            }
            PaletteItem::Command { id, .. } => {
                if id == "workspace.quick_open" {
                    self.open_mode(PaletteMode::QuickOpen, window, cx);
                    return;
                }
                self.close(false, window, cx);
                let shell = self.shell.clone();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.execute_command_by_id(id, window, cx);
                    });
                });
            }
        }
    }

    fn activate_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_index(self.selected_index, window, cx);
    }

    fn on_capture_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            return;
        }
        let mods = event.keystroke.modifiers;
        let plain = !mods.control && !mods.alt && !mods.platform && !mods.function;
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.close(true, window, cx);
            }
            "up" if plain && !mods.shift => {
                cx.stop_propagation();
                self.select_prev(cx);
            }
            "down" if plain && !mods.shift => {
                cx.stop_propagation();
                self.select_next(cx);
            }
            "enter" if plain && !mods.shift => {
                cx.stop_propagation();
                self.activate_selected(window, cx);
            }
            _ => {}
        }
    }

    fn on_action_escape(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        self.close(true, window, cx);
    }

    fn on_action_enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_selected(window, cx);
    }
}

fn highlighted_text(
    text: String,
    ranges: &[Range<usize>],
    highlight: HighlightStyle,
) -> AnyElement {
    let valid: Vec<(Range<usize>, HighlightStyle)> = ranges
        .iter()
        .filter(|range| {
            !range.is_empty()
                && range.end <= text.len()
                && text.is_char_boundary(range.start)
                && text.is_char_boundary(range.end)
        })
        .map(|range| (range.clone(), highlight))
        .collect();
    if valid.is_empty() {
        text.into_any_element()
    } else {
        StyledText::new(text)
            .with_highlights(valid)
            .into_any_element()
    }
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return Empty.into_any_element();
        }

        let (mode, items) = self.compute_items(cx);
        if !items.is_empty() && self.selected_index >= items.len() {
            self.selected_index = items.len() - 1;
        }

        let theme = cx.theme();
        let bg = theme.popover;
        let border = theme.border;
        let fg = theme.foreground;
        let muted_fg = theme.muted_foreground;
        let hover_bg = theme.muted;
        let primary = theme.primary;
        let selected_bg = primary.alpha(0.18);
        let badge_bg = theme.muted;
        let highlight_style = HighlightStyle {
            color: Some(primary),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let scrim = if theme.is_dark() {
            hsla(0., 0., 0., 0.45)
        } else {
            hsla(0., 0., 0., 0.22)
        };
        let has_project = self.shared.session.borrow().is_some();

        let mode_pill =
            |id: &'static str, label: &'static str, target_mode: PaletteMode, active: bool| {
                div()
                    .id(id)
                    .test_support()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .text_xs()
                    .font_medium()
                    .cursor_pointer()
                    .when(active, |pill| {
                        pill.bg(primary.alpha(0.2)).text_color(primary)
                    })
                    .when(!active, |pill| {
                        pill.text_color(muted_fg)
                            .hover(move |s| s.bg(hover_bg).text_color(fg))
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.switch_mode(target_mode, window, cx);
                        }),
                    )
                    .child(label)
            };

        let result_list: AnyElement = if items.is_empty() {
            let empty_text = match mode {
                PaletteMode::QuickOpen if !has_project => {
                    "Open a project to search files, or type > for commands."
                }
                PaletteMode::QuickOpen => "No matching project files.",
                PaletteMode::Commands => "No matching commands.",
            };
            div()
                .id("command-palette-empty")
                .test_support()
                .px_4()
                .py_6()
                .text_center()
                .text_sm()
                .text_color(muted_fg)
                .child(empty_text)
                .into_any_element()
        } else {
            let rows = items.into_iter().enumerate().map(|(index, item)| {
                let selected = index == self.selected_index;
                match item {
                    PaletteItem::File {
                        file_name,
                        directory,
                        relative_path,
                        role_badge,
                        read_only,
                        dirty,
                        name_highlights,
                        dir_highlights,
                        ..
                    } => {
                        let name_el =
                            highlighted_text(file_name.clone(), &name_highlights, highlight_style);
                        let dir_el = if directory.is_empty() {
                            None
                        } else {
                            Some(highlighted_text(
                                directory.clone(),
                                &dir_highlights,
                                highlight_style,
                            ))
                        };
                        div()
                            .id(("command-palette-item", index))
                            .test_support()
                            .aria_label(format!("{relative_path} ({role_badge})"))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .when(selected, |row| row.bg(selected_bg))
                            .when(!selected, |row| row.hover(move |s| s.bg(hover_bg)))
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if this.selected_index != index {
                                    this.selected_index = index;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.activate_index(index, window, cx);
                            }))
                            .child(Icon::new(IconName::File).xsmall().text_color(if selected {
                                primary
                            } else {
                                muted_fg
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap_2()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_sm()
                                            .font_medium()
                                            .text_color(fg)
                                            .child(name_el),
                                    )
                                    .when(dirty, |row| {
                                        row.child(
                                            div()
                                                .flex_none()
                                                .size(px(6.))
                                                .rounded_full()
                                                .bg(primary),
                                        )
                                    })
                                    .when_some(dir_el, |row, dir| {
                                        row.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_xs()
                                                .text_color(muted_fg)
                                                .child(dir),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(badge_bg)
                                    .text_xs()
                                    .text_color(if read_only { muted_fg } else { fg })
                                    .child(role_badge),
                            )
                            .into_any_element()
                    }
                    PaletteItem::Command {
                        label,
                        category,
                        label_highlights,
                        keystrokes,
                        ..
                    } => {
                        let label_el =
                            highlighted_text(label.to_owned(), &label_highlights, highlight_style);
                        let shortcut_summary =
                            keystrokes.first().map(Kbd::format).unwrap_or_default();
                        let aria = if shortcut_summary.is_empty() {
                            format!("{category}: {label}")
                        } else {
                            format!("{category}: {label} ({shortcut_summary})")
                        };
                        div()
                            .id(("command-palette-item", index))
                            .test_support()
                            .aria_label(aria)
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .when(selected, |row| row.bg(selected_bg))
                            .when(!selected, |row| row.hover(move |s| s.bg(hover_bg)))
                            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                if this.selected_index != index {
                                    this.selected_index = index;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.activate_index(index, window, cx);
                            }))
                            .child(
                                div()
                                    .flex_none()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .bg(badge_bg)
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(category),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_sm()
                                    .text_color(fg)
                                    .child(label_el),
                            )
                            .when(!keystrokes.is_empty(), |row| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .flex()
                                        .items_center()
                                        .gap_1()
                                        .children(keystrokes.into_iter().take(1).map(Kbd::new)),
                                )
                            })
                            .into_any_element()
                    }
                }
            });

            div()
                .id("command-palette-results")
                .test_support()
                .w_full()
                .max_h(px(340.))
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("command-palette-results-scroll")
                        .w_full()
                        .max_h(px(340.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .p_1()
                        .children(rows)
                        .smooth_scroll(&self.scroll),
                )
                .vertical_scrollbar(self.scroll.scroll_handle())
                .into_any_element()
        };

        div()
            .id("command-palette-backdrop")
            .test_support()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .left_0()
            .occlude()
            .bg(scrim)
            .flex()
            .flex_col()
            .items_center()
            .pt(px(56.))
            .key_context(COMMAND_PALETTE_CONTEXT)
            .capture_key_down(cx.listener(Self::on_capture_key_down))
            .on_action(cx.listener(Self::on_action_escape))
            .on_action(cx.listener(Self::on_action_enter))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.close(true, window, cx);
                }),
            )
            .child(
                div()
                    .id("command-palette-modal")
                    .test_support()
                    .w(px(620.))
                    .max_w(relative(0.9))
                    .flex()
                    .flex_col()
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .rounded(px(10.))
                    .shadow_xl()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .border_b_1()
                            .border_color(border)
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&self.query_input)
                                        .id("command-palette-input")
                                        .focus_bordered(false)
                                        .w_full()
                                        .shadow_none(),
                                ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(mode_pill(
                                        "command-palette-mode-files",
                                        "Files",
                                        PaletteMode::QuickOpen,
                                        mode == PaletteMode::QuickOpen,
                                    ))
                                    .child(mode_pill(
                                        "command-palette-mode-commands",
                                        "Commands",
                                        PaletteMode::Commands,
                                        mode == PaletteMode::Commands,
                                    )),
                            ),
                    )
                    .child(result_list)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_1p5()
                            .border_t_1()
                            .border_color(border)
                            .text_xs()
                            .text_color(muted_fg)
                            .child(match mode {
                                PaletteMode::QuickOpen => "Type > for commands",
                                PaletteMode::Commands => "Backspace > to search files",
                            })
                            .child("↑↓ Navigate · ↵ Open · Esc Dismiss"),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PaletteMode, fuzzy_match, fuzzy_match_file, parse_palette_input, workspace_command_specs,
    };

    #[test]
    fn fuzzy_match_handles_empty_exact_prefix_boundaries_and_non_matches() {
        let empty = fuzzy_match("", "alchitry_top.luc").unwrap();
        assert_eq!(empty.score, 0);
        assert!(empty.matched_ranges.is_empty());

        assert!(fuzzy_match("xyz", "alchitry_top.luc").is_none());
        assert!(fuzzy_match("longer_query", "short").is_none());

        let exact = fuzzy_match("top", "top").unwrap();
        let prefix = fuzzy_match("top", "top_module").unwrap();
        let boundary = fuzzy_match("top", "alchitry_top.luc").unwrap();
        let scattered = fuzzy_match("top", "test_output_pin").unwrap();

        assert!(exact.score > prefix.score);
        assert!(prefix.score > boundary.score);
        assert!(boundary.score > scattered.score);

        // Matched ranges reconstruct the matched characters cleanly.
        let text = "alchitry_top.luc";
        let matched_text: String = boundary
            .matched_ranges
            .iter()
            .map(|r| &text[r.clone()])
            .collect();
        assert_eq!(matched_text, "top");
    }

    #[test]
    fn fuzzy_match_supports_camel_case_and_unicode_byte_boundaries() {
        let camel = fuzzy_match("telw", "ToggleEditorLineWrap").unwrap();
        let target = "ToggleEditorLineWrap";
        let reconstructed: String = camel
            .matched_ranges
            .iter()
            .map(|r| &target[r.clone()])
            .collect();
        assert_eq!(reconstructed, "TELW");

        let unicode = "café_top.luc";
        let matched = fuzzy_match("fé_t", unicode).unwrap();
        for range in &matched.matched_ranges {
            assert!(unicode.is_char_boundary(range.start));
            assert!(unicode.is_char_boundary(range.end));
        }
        let reconstructed_unicode: String = matched
            .matched_ranges
            .iter()
            .map(|r| &unicode[r.clone()])
            .collect();
        assert_eq!(reconstructed_unicode, "fé_t");
    }

    #[test]
    fn fuzzy_match_file_prefers_filename_over_directory_and_splits_highlights() {
        let name_hit = fuzzy_match_file("top", "alchitry_top.luc", "source/alchitry_top.luc")
            .expect("should match filename");
        let dir_hit = fuzzy_match_file("top", "helper.luc", "top_dir/helper.luc")
            .expect("should match directory");
        assert!(name_hit.score > dir_hit.score);
        assert!(!name_hit.name_highlights.is_empty());
        assert!(name_hit.dir_highlights.is_empty());

        let path_hit = fuzzy_match_file("src/top", "alchitry_top.luc", "source/alchitry_top.luc")
            .expect("should match across path");
        assert!(!path_hit.dir_highlights.is_empty());
        assert!(!path_hit.name_highlights.is_empty());
    }

    #[test]
    fn parse_palette_input_switches_between_quick_open_and_command_mode() {
        assert_eq!(
            parse_palette_input("alchitry_top"),
            (PaletteMode::QuickOpen, "alchitry_top")
        );
        assert_eq!(parse_palette_input(">"), (PaletteMode::Commands, ""));
        assert_eq!(
            parse_palette_input("> build"),
            (PaletteMode::Commands, "build")
        );
        assert_eq!(
            parse_palette_input("  >Save"),
            (PaletteMode::Commands, "Save")
        );
    }

    #[test]
    fn all_workspace_commands_are_discoverable_and_handled() {
        let ids: Vec<&str> = workspace_command_specs().map(|spec| spec.id).collect();
        assert!(ids.contains(&"file.open_project"));
        assert!(ids.contains(&"file.save"));
        assert!(ids.contains(&"build.build_project"));
        assert!(ids.contains(&"editor.format_document"));
        assert!(ids.contains(&"workspace.find_in_project"));
        assert!(ids.contains(&"workspace.replace_in_project"));
        assert!(ids.contains(&"workspace.quick_open"));
        assert!(!ids.contains(&"workspace.command_palette"));

        for id in ids {
            assert!(
                crate::workspace::actions::is_supported_palette_command(id),
                "command palette shortcut `{id}` is missing from execute_command_by_id"
            );
        }
    }
}
