//! Subtle symbol occurrence highlighting for `EditorTabPanel`.
//!
//! When the caret rests on a signal, port, parameter, module, instance,
//! struct, enum, or constraint pin symbol, all occurrences of that symbol in
//! the active file are highlighted with a subtle background fill.

use std::ops::Range;

use alchitry_project::Language;
use gpui_kit::{
    base::input::{RangeDecoration, RangeDecorationStyle, Rope},
    component::ActiveTheme,
    *,
};
use text_size::TextSize;

use super::EditorTabPanel;

const MAX_HIGHLIGHT_SELECTION_BYTES: usize = 256;
const MAX_IDENTIFIER_SCAN_BYTES: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SymbolHighlightStateKey {
    cursor: usize,
    selection_start: usize,
    selection_end: usize,
    revision: u64,
    analysis_epoch: u64,
    is_dark: bool,
}

pub(super) fn supports_symbol_highlights(language: Language) -> bool {
    matches!(
        language,
        Language::Lucid | Language::SystemVerilog | Language::SystemVerilogHeader | Language::Acf
    )
}

fn is_identifier_byte(byte: u8, allow_dollar: bool) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || (allow_dollar && byte == b'$')
}

fn is_keyword(language: Language, word: &str) -> bool {
    match language {
        Language::Lucid => matches!(
            word,
            "module"
                | "global"
                | "always"
                | "sig"
                | "dff"
                | "const"
                | "enum"
                | "struct"
                | "input"
                | "output"
                | "inout"
                | "signed"
                | "if"
                | "else"
                | "case"
                | "default"
                | "repeat"
                | "test"
                | "fun"
                | "testbench"
                | "var"
        ),
        Language::SystemVerilog | Language::SystemVerilogHeader => matches!(
            word,
            "module"
                | "endmodule"
                | "input"
                | "output"
                | "inout"
                | "logic"
                | "wire"
                | "reg"
                | "assign"
                | "always"
                | "always_ff"
                | "always_comb"
                | "always_latch"
                | "begin"
                | "end"
                | "if"
                | "else"
                | "case"
                | "casex"
                | "casez"
                | "endcase"
                | "default"
                | "for"
                | "while"
                | "parameter"
                | "localparam"
                | "signed"
                | "unsigned"
                | "posedge"
                | "negedge"
                | "initial"
                | "function"
                | "endfunction"
                | "task"
                | "endtask"
                | "generate"
                | "endgenerate"
                | "genvar"
                | "struct"
                | "enum"
                | "typedef"
                | "package"
                | "endpackage"
                | "timescale"
        ),
        Language::Acf => matches!(
            word,
            "pin" | "clock" | "pulldown" | "pullup" | "standard" | "native"
        ),
        _ => false,
    }
}

fn word_touching_cursor(language: Language, text: &str, cursor: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let allow_dollar = matches!(
        language,
        Language::SystemVerilog | Language::SystemVerilogHeader
    );
    let anchor = if bytes
        .get(cursor)
        .is_some_and(|&byte| is_identifier_byte(byte, allow_dollar))
    {
        cursor
    } else if cursor > 0
        && bytes
            .get(cursor - 1)
            .is_some_and(|&byte| is_identifier_byte(byte, allow_dollar))
    {
        cursor - 1
    } else {
        return None;
    };
    let mut start = anchor;
    while start > 0 && is_identifier_byte(bytes[start - 1], allow_dollar) {
        start -= 1;
    }
    let mut end = anchor + 1;
    while end < bytes.len() && is_identifier_byte(bytes[end], allow_dollar) {
        end += 1;
    }
    text.get(start..end)
}

pub(super) fn cursor_touches_candidate_symbol(
    language: Language,
    text: &str,
    cursor: usize,
) -> bool {
    let Some(word) = word_touching_cursor(language, text, cursor) else {
        return false;
    };
    // Skip purely numeric tokens and language keywords without querying analysis.
    word.bytes().next().is_some_and(|b| !b.is_ascii_digit()) && !is_keyword(language, word)
}

fn selection_is_identifier_fragment(language: Language, selected: &str) -> bool {
    let allow_dollar = matches!(
        language,
        Language::SystemVerilog | Language::SystemVerilogHeader
    );
    !selected.is_empty()
        && selected
            .bytes()
            .all(|byte| is_identifier_byte(byte, allow_dollar))
}

fn selection_within_any(ranges: &[Range<usize>], cursor: usize, selection: &Range<usize>) -> bool {
    if selection.is_empty() {
        ranges
            .iter()
            .any(|range| range.start <= cursor && cursor <= range.end)
    } else {
        ranges
            .iter()
            .any(|range| range.start <= selection.start && selection.end <= range.end)
    }
}

fn floor_char_boundary(rope: &Rope, mut offset: usize) -> usize {
    let len = rope.len();
    offset = offset.min(len);
    while offset > 0 && !rope.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn ceil_char_boundary(rope: &Rope, mut offset: usize) -> usize {
    let len = rope.len();
    offset = offset.min(len);
    while offset < len && !rope.is_char_boundary(offset) {
        offset += 1;
    }
    offset
}

fn symbol_highlight_color(is_dark: bool) -> Hsla {
    if is_dark {
        rgb(0xffffff).alpha(0.11).into()
    } else {
        rgb(0x000000).alpha(0.09).into()
    }
}

impl EditorTabPanel {
    #[cfg(test)]
    pub(crate) fn symbol_highlight_ranges(&self, cx: &App) -> Vec<Range<usize>> {
        self.symbol_highlight_decorations.get_ranges(cx)
    }

    pub(super) fn clear_symbol_highlights(&mut self, cx: &mut App) {
        self._symbol_highlight_task = None;
        self.symbol_highlight_cache_key = None;
        if !self.symbol_highlight_ranges.is_empty() {
            self.symbol_highlight_ranges.clear();
            self.symbol_highlight_decorations.clear(cx);
        }
    }

    fn apply_symbol_highlight_decorations(&self, is_dark: bool, cx: &mut App) {
        if self.symbol_highlight_ranges.is_empty() {
            self.symbol_highlight_decorations.clear(cx);
            return;
        }
        let color = symbol_highlight_color(is_dark);
        let decorations = self
            .symbol_highlight_ranges
            .iter()
            .cloned()
            .map(|range| {
                RangeDecoration::new(range)
                    .with_style(RangeDecorationStyle::Fill)
                    .with_color(color)
            })
            .collect();
        self.symbol_highlight_decorations.set(decorations, cx);
    }

    pub(crate) fn refresh_symbol_highlights(&mut self, cx: &mut Context<Self>) {
        let Some((revision, language)) = self
            .shared
            .documents
            .borrow()
            .get(self.file)
            .map(|doc| (doc.revision, doc.language))
        else {
            self.clear_symbol_highlights(cx);
            return;
        };

        let (cursor, selection) = {
            let state = self.editor.read(cx);
            (state.cursor(), state.selected_range())
        };
        let is_dark = cx.theme().is_dark();
        let state_key = SymbolHighlightStateKey {
            cursor,
            selection_start: selection.start,
            selection_end: selection.end,
            revision,
            analysis_epoch: self.analysis_epoch,
            is_dark,
        };
        if self.last_symbol_highlight_state == Some(state_key) {
            return;
        }
        self.last_symbol_highlight_state = Some(state_key);

        if !supports_symbol_highlights(language) {
            self.clear_symbol_highlights(cx);
            return;
        }

        let may_be_symbol = {
            let state = self.editor.read(cx);
            let rope = state.text();
            let len = rope.len();
            if selection.is_empty() {
                let win_start = floor_char_boundary(
                    rope,
                    cursor.saturating_sub(MAX_IDENTIFIER_SCAN_BYTES).min(len),
                );
                let win_end =
                    ceil_char_boundary(rope, (cursor + MAX_IDENTIFIER_SCAN_BYTES).min(len));
                let window_text = rope.slice(win_start..win_end).to_string();
                cursor_touches_candidate_symbol(
                    language,
                    &window_text,
                    cursor.saturating_sub(win_start),
                )
            } else {
                let sel_start = selection.start.min(len);
                let sel_end = selection.end.min(len);
                sel_end > sel_start
                    && sel_end - sel_start <= MAX_HIGHLIGHT_SELECTION_BYTES
                    && rope.is_char_boundary(sel_start)
                    && rope.is_char_boundary(sel_end)
                    && selection_is_identifier_fragment(
                        language,
                        &rope.slice(sel_start..sel_end).to_string(),
                    )
            }
        };
        if !may_be_symbol {
            self.clear_symbol_highlights(cx);
            return;
        }

        let cache_key = (revision, self.analysis_epoch);
        if self.symbol_highlight_cache_key == Some(cache_key)
            && !self.symbol_highlight_ranges.is_empty()
            && selection_within_any(&self.symbol_highlight_ranges, cursor, &selection)
        {
            if self.symbol_highlight_is_dark != is_dark {
                self.symbol_highlight_is_dark = is_dark;
                self.apply_symbol_highlight_decorations(is_dark, cx);
            }
            return;
        }

        let still_on_cached_symbol = !self.symbol_highlight_ranges.is_empty()
            && self
                .symbol_highlight_cache_key
                .is_some_and(|(cached_rev, _)| cached_rev == revision)
            && selection_within_any(&self.symbol_highlight_ranges, cursor, &selection);
        if !still_on_cached_symbol {
            self.clear_symbol_highlights(cx);
        }

        let receiver = {
            let session_ref = self.shared.session.borrow();
            let Some(session) = session_ref.as_ref() else {
                return;
            };
            session.analysis.document_highlights(
                self.file,
                TextSize::from(cursor.min(u32::MAX as usize) as u32),
                revision,
            )
        };
        let expected_generation = self.shared.generation.get();
        let shared = self.shared.clone();
        let file = self.file;
        let panel = cx.entity().downgrade();
        self._symbol_highlight_task = Some(cx.spawn(async move |_, cx| {
            let raw_ranges = match receiver.recv().await {
                Ok(Ok(ranges)) => ranges,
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
                    if panel.last_symbol_highlight_state != Some(state_key) {
                        return;
                    }
                    let text_len = panel.editor.read(cx).text().len();
                    let mut ranges: Vec<Range<usize>> = raw_ranges
                        .into_iter()
                        .filter_map(|range| {
                            let start = usize::from(range.start()).min(text_len);
                            let end = usize::from(range.end()).min(text_len);
                            (end > start).then_some(start..end)
                        })
                        .collect();
                    if !selection.is_empty()
                        && !ranges.iter().any(|range| {
                            range.start <= selection.start && selection.end <= range.end
                        })
                    {
                        ranges.clear();
                    }
                    let current_is_dark = cx.theme().is_dark();
                    let theme_changed = panel.symbol_highlight_is_dark != current_is_dark;
                    panel.symbol_highlight_cache_key = Some(cache_key);
                    panel.symbol_highlight_is_dark = current_is_dark;
                    if panel.symbol_highlight_ranges != ranges || theme_changed {
                        panel.symbol_highlight_ranges = ranges;
                        panel.apply_symbol_highlight_decorations(current_is_dark, cx);
                    }
                });
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use alchitry_project::Language;

    use super::{cursor_touches_candidate_symbol, selection_is_identifier_fragment};

    #[test]
    fn identifier_touch_and_selection_checks_handle_boundaries() {
        let text = "  sig my_sig = 123;";
        let sig_start = text.find("my_sig").unwrap();
        let sig_end = sig_start + "my_sig".len();

        assert!(!cursor_touches_candidate_symbol(Language::Lucid, text, 0));
        assert!(!cursor_touches_candidate_symbol(Language::Lucid, text, 3));
        assert!(cursor_touches_candidate_symbol(
            Language::Lucid,
            text,
            sig_start
        ));
        assert!(cursor_touches_candidate_symbol(
            Language::Lucid,
            text,
            sig_start + 3
        ));
        assert!(cursor_touches_candidate_symbol(
            Language::Lucid,
            text,
            sig_end
        ));
        assert!(!cursor_touches_candidate_symbol(
            Language::Lucid,
            text,
            sig_end + 1
        ));
        assert!(!cursor_touches_candidate_symbol(
            Language::Lucid,
            text,
            text.find("123").unwrap() + 1
        ));

        assert!(selection_is_identifier_fragment(Language::Lucid, "my_sig"));
        assert!(!selection_is_identifier_fragment(
            Language::Lucid,
            "my_sig "
        ));
        assert!(!selection_is_identifier_fragment(Language::Lucid, "a.b"));
        assert!(selection_is_identifier_fragment(
            Language::SystemVerilog,
            "foo$bar"
        ));
        assert!(!selection_is_identifier_fragment(
            Language::Lucid,
            "foo$bar"
        ));
    }
}
