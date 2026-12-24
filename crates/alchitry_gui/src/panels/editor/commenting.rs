use std::{collections::BTreeSet, ops::Range};

use alchitry_project::{ConstraintFormat, Language};

pub(super) fn line_comment_prefix(language: Language) -> Option<&'static str> {
    match language {
        Language::Lucid
        | Language::SystemVerilog
        | Language::SystemVerilogHeader
        | Language::Acf
        | Language::NativeConstraint(ConstraintFormat::Acf) => Some("//"),
        Language::Python
        | Language::NativeConstraint(
            ConstraintFormat::Xdc | ConstraintFormat::Pcf | ConstraintFormat::Sdc,
        ) => Some("#"),
        Language::Alp | Language::Xci => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LineCommentEdit {
    /// Byte range in the original text to replace.
    pub(super) replace_range: Range<usize>,
    /// Replacement text for `replace_range`.
    pub(super) replacement: String,
    /// Resulting `(range, reversed)` selections (active selection first) in the updated text.
    pub(super) new_selections: Vec<(Range<usize>, bool)>,
}

#[derive(Clone, Copy, Debug)]
struct LineSpan {
    start: usize,
    content_end: usize,
    full_end: usize,
}

#[derive(Clone, Copy, Debug)]
enum LineDelta {
    Unchanged,
    Inserted { at: usize, len: usize },
    Removed { at: usize, len: usize },
}

#[derive(Clone, Copy, Debug)]
struct UpdatedLineInfo {
    start: usize,
    content_end: usize,
    delta: LineDelta,
}

pub(super) fn compute_toggle_line_comment(
    text: &str,
    selections: &[(Range<usize>, bool)],
    prefix: &str,
) -> Option<LineCommentEdit> {
    if selections.is_empty() || prefix.is_empty() {
        return None;
    }

    let lines = collect_lines(text);
    let mut normalized_selections = Vec::with_capacity(selections.len());
    let mut affected_lines = BTreeSet::new();

    for (range, reversed) in selections {
        let start = floor_char_boundary(text, range.start.min(text.len()));
        let end = floor_char_boundary(text, range.end.min(text.len())).max(start);
        let (start_line, end_line) = affected_line_range(&lines, start..end);
        for line_idx in start_line..=end_line {
            affected_lines.insert(line_idx);
        }
        normalized_selections.push((start..end, *reversed, end_line));
    }

    let min_line = *affected_lines.first()?;
    let max_line = *affected_lines.last()?;

    let has_non_blank = affected_lines
        .iter()
        .any(|&idx| !line_content(text, lines[idx]).trim().is_empty());
    let should_uncomment = has_non_blank
        && affected_lines.iter().all(|&idx| {
            let content = line_content(text, lines[idx]);
            content.trim().is_empty() || content.trim_start().starts_with(prefix)
        });
    let common_indent = if !should_uncomment && has_non_blank {
        common_indent_len(text, &lines, &affected_lines)
    } else {
        0
    };

    let replace_start = lines[min_line].start;
    let replace_end = lines[max_line].content_end;
    let mut replacement = String::with_capacity(
        (replace_end - replace_start) + affected_lines.len() * (prefix.len() + 1),
    );
    let mut updated_lines = Vec::with_capacity(max_line - min_line + 1);

    for idx in min_line..=max_line {
        let content = line_content(text, lines[idx]);
        let updated_start = replace_start + replacement.len();
        let delta = if affected_lines.contains(&idx) {
            if should_uncomment {
                let ws_len = leading_whitespace(content).len();
                let rest = &content[ws_len..];
                if let Some(after_prefix) = rest.strip_prefix(prefix) {
                    let (trimmed, removed_len) = match after_prefix.strip_prefix(' ') {
                        Some(stripped) => (stripped, prefix.len() + 1),
                        None => (after_prefix, prefix.len()),
                    };
                    replacement.push_str(&content[..ws_len]);
                    replacement.push_str(trimmed);
                    LineDelta::Removed {
                        at: ws_len,
                        len: removed_len,
                    }
                } else {
                    replacement.push_str(content);
                    LineDelta::Unchanged
                }
            } else if has_non_blank && content.trim().is_empty() {
                replacement.push_str(content);
                LineDelta::Unchanged
            } else {
                let insert_at = if has_non_blank {
                    common_indent.min(content.len())
                } else {
                    leading_whitespace(content).len()
                };
                replacement.push_str(&content[..insert_at]);
                replacement.push_str(prefix);
                replacement.push(' ');
                replacement.push_str(&content[insert_at..]);
                LineDelta::Inserted {
                    at: insert_at,
                    len: prefix.len() + 1,
                }
            }
        } else {
            replacement.push_str(content);
            LineDelta::Unchanged
        };
        let updated_content_end = replace_start + replacement.len();
        updated_lines.push(UpdatedLineInfo {
            start: updated_start,
            content_end: updated_content_end,
            delta,
        });
        if idx < max_line {
            replacement.push_str(&text[lines[idx].content_end..lines[idx].full_end]);
        }
    }

    let total_delta = replacement.len() as isize - (replace_end - replace_start) as isize;
    let should_advance = affected_lines.len() == 1
        && normalized_selections
            .iter()
            .all(|(range, _, _)| range.start == range.end);

    let mut new_selections = Vec::with_capacity(normalized_selections.len());
    for (range, reversed, end_line) in normalized_selections {
        if should_advance {
            let cursor = range.end;
            let cursor_line = line_index_at(&lines, cursor);
            let cursor_col_bytes = cursor
                .min(lines[cursor_line].content_end)
                .saturating_sub(lines[cursor_line].start);
            let cursor_col_chars = text
                [lines[cursor_line].start..lines[cursor_line].start + cursor_col_bytes]
                .chars()
                .count();
            let target_line = end_line + 1;
            let new_cursor = if target_line < lines.len() {
                let (target_start, target_content) = if target_line <= max_line {
                    let info = updated_lines[target_line - min_line];
                    let slice_start = info.start - replace_start;
                    let slice_end = info.content_end - replace_start;
                    (info.start, &replacement[slice_start..slice_end])
                } else {
                    let target_start = (lines[target_line].start as isize + total_delta) as usize;
                    (target_start, line_content(text, lines[target_line]))
                };
                target_start + char_col_to_byte_offset(target_content, cursor_col_chars)
            } else {
                map_offset_in_updated_text(
                    cursor,
                    &lines,
                    min_line,
                    max_line,
                    &updated_lines,
                    total_delta,
                    false,
                )
            };
            new_selections.push((new_cursor..new_cursor, false));
        } else {
            let preserve_line_start = range.start < range.end;
            let new_start = map_offset_in_updated_text(
                range.start,
                &lines,
                min_line,
                max_line,
                &updated_lines,
                total_delta,
                preserve_line_start,
            );
            let new_end = map_offset_in_updated_text(
                range.end,
                &lines,
                min_line,
                max_line,
                &updated_lines,
                total_delta,
                preserve_line_start,
            )
            .max(new_start);
            let new_reversed = reversed && new_start < new_end;
            new_selections.push((new_start..new_end, new_reversed));
        }
    }

    Some(LineCommentEdit {
        replace_range: replace_start..replace_end,
        replacement,
        new_selections,
    })
}

fn map_offset_in_updated_text(
    offset: usize,
    lines: &[LineSpan],
    min_line: usize,
    max_line: usize,
    updated_lines: &[UpdatedLineInfo],
    total_delta: isize,
    preserve_line_start: bool,
) -> usize {
    let line_idx = line_index_at(lines, offset);
    if line_idx < min_line {
        return offset;
    }
    if line_idx > max_line {
        return (offset as isize + total_delta) as usize;
    }
    let orig_line = lines[line_idx];
    let info = updated_lines[line_idx - min_line];
    if offset > orig_line.content_end {
        return info.content_end + (offset - orig_line.content_end);
    }
    let col = offset - orig_line.start;
    let shifted_col = match info.delta {
        LineDelta::Unchanged => col,
        LineDelta::Inserted { at, len } => {
            if preserve_line_start && col == 0 {
                0
            } else if col >= at {
                col + len
            } else {
                col
            }
        }
        LineDelta::Removed { at, len } => {
            if col <= at {
                col
            } else if col <= at + len {
                at
            } else {
                col - len
            }
        }
    };
    let max_col = info.content_end - info.start;
    info.start + shifted_col.min(max_col)
}

fn collect_lines(text: &str) -> Vec<LineSpan> {
    let mut lines = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    for (idx, &byte) in bytes.iter().enumerate() {
        if byte == b'\n' {
            let content_end = if idx > start && bytes[idx - 1] == b'\r' {
                idx - 1
            } else {
                idx
            };
            lines.push(LineSpan {
                start,
                content_end,
                full_end: idx + 1,
            });
            start = idx + 1;
        }
    }
    let content_end = if bytes.len() > start && bytes[bytes.len() - 1] == b'\r' {
        bytes.len() - 1
    } else {
        bytes.len()
    };
    lines.push(LineSpan {
        start,
        content_end,
        full_end: bytes.len(),
    });
    lines
}

fn line_content(text: &str, line: LineSpan) -> &str {
    &text[line.start..line.content_end]
}

fn line_index_at(lines: &[LineSpan], offset: usize) -> usize {
    lines
        .partition_point(|line| line.full_end <= offset)
        .min(lines.len().saturating_sub(1))
}

fn affected_line_range(lines: &[LineSpan], range: Range<usize>) -> (usize, usize) {
    let start_line = line_index_at(lines, range.start);
    if range.start == range.end {
        return (start_line, start_line);
    }
    let mut end_line = line_index_at(lines, range.end);
    if end_line > start_line && range.end == lines[end_line].start {
        end_line -= 1;
    }
    (start_line, end_line)
}

fn leading_whitespace(line: &str) -> &str {
    let len = line
        .bytes()
        .take_while(|&byte| byte == b' ' || byte == b'\t')
        .count();
    &line[..len]
}

fn common_indent_len(text: &str, lines: &[LineSpan], affected: &BTreeSet<usize>) -> usize {
    let mut common: Option<&str> = None;
    for &idx in affected {
        let content = line_content(text, lines[idx]);
        if content.trim().is_empty() {
            continue;
        }
        let ws = leading_whitespace(content);
        common = Some(match common {
            None => ws,
            Some(prev) => {
                let shared = prev
                    .bytes()
                    .zip(ws.bytes())
                    .take_while(|(a, b)| a == b)
                    .count();
                &prev[..shared]
            }
        });
    }
    common.map_or(0, str::len)
}

fn char_col_to_byte_offset(line: &str, char_col: usize) -> usize {
    line.char_indices()
        .nth(char_col)
        .map_or(line.len(), |(byte_idx, _)| byte_idx)
}

fn floor_char_boundary(text: &str, mut offset: usize) -> usize {
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

#[cfg(test)]
mod tests {
    use alchitry_project::{ConstraintFormat, Language};

    use super::{compute_toggle_line_comment, line_comment_prefix};

    fn apply_single(
        text: &str,
        range: std::ops::Range<usize>,
        reversed: bool,
        prefix: &str,
    ) -> (String, std::ops::Range<usize>, bool) {
        let edit = compute_toggle_line_comment(text, &[(range, reversed)], prefix).unwrap();
        let mut updated = String::new();
        updated.push_str(&text[..edit.replace_range.start]);
        updated.push_str(&edit.replacement);
        updated.push_str(&text[edit.replace_range.end..]);
        let (next_range, next_reversed) = edit.new_selections[0].clone();
        assert!(updated.is_char_boundary(next_range.start));
        assert!(updated.is_char_boundary(next_range.end));
        (updated, next_range, next_reversed)
    }

    #[test]
    fn language_comment_prefixes_match_supported_file_types() {
        assert_eq!(line_comment_prefix(Language::Lucid), Some("//"));
        assert_eq!(line_comment_prefix(Language::SystemVerilog), Some("//"));
        assert_eq!(
            line_comment_prefix(Language::SystemVerilogHeader),
            Some("//")
        );
        assert_eq!(line_comment_prefix(Language::Acf), Some("//"));
        assert_eq!(
            line_comment_prefix(Language::NativeConstraint(ConstraintFormat::Acf)),
            Some("//")
        );
        assert_eq!(line_comment_prefix(Language::Python), Some("#"));
        assert_eq!(
            line_comment_prefix(Language::NativeConstraint(ConstraintFormat::Xdc)),
            Some("#")
        );
        assert_eq!(
            line_comment_prefix(Language::NativeConstraint(ConstraintFormat::Pcf)),
            Some("#")
        );
        assert_eq!(
            line_comment_prefix(Language::NativeConstraint(ConstraintFormat::Sdc)),
            Some("#")
        );
        assert_eq!(line_comment_prefix(Language::Alp), None);
        assert_eq!(line_comment_prefix(Language::Xci), None);
    }

    #[test]
    fn no_selection_comments_current_line_and_moves_cursor_down_preserving_column() {
        let text = "    sig a\n    sig b\n    sig c\n";
        let cursor = 6; // "    si|g a" (col 6)
        let (updated, next_range, next_reversed) = apply_single(text, cursor..cursor, false, "//");

        assert_eq!(updated, "    // sig a\n    sig b\n    sig c\n");
        let line1_start = updated.find("    sig b").unwrap();
        assert_eq!(next_range, (line1_start + 6)..(line1_start + 6));
        assert!(!next_reversed);

        // Pressing again comments the next line and moves down again.
        let (updated2, next_range2, _) = apply_single(&updated, next_range, false, "//");
        assert_eq!(updated2, "    // sig a\n    // sig b\n    sig c\n");
        let line2_start = updated2.find("    sig c").unwrap();
        assert_eq!(next_range2, (line2_start + 6)..(line2_start + 6));
    }

    #[test]
    fn cursor_column_clamps_to_shorter_following_line() {
        let text = "    sig very_long_name\nhi\n";
        let cursor = 20;
        let (updated, next_range, _) = apply_single(text, cursor..cursor, false, "//");

        assert_eq!(updated, "    // sig very_long_name\nhi\n");
        let expected = updated.find("hi").unwrap() + 2;
        assert_eq!(next_range, expected..expected);
    }

    #[test]
    fn multi_line_selection_comments_all_lines_without_moving_caret_and_round_trips() {
        let text = "module top {\n    always {\n        sig x\n        x = 1\n    }\n}\n";
        let start = text.find("always").unwrap();
        let end = text.find("x = 1").unwrap() + 5;
        let (updated, next_range, next_reversed) = apply_single(text, start..end, false, "//");

        assert_eq!(
            updated,
            "module top {\n    // always {\n    //     sig x\n    //     x = 1\n    }\n}\n"
        );
        assert_eq!(next_range.start, updated.find("always").unwrap());
        assert_eq!(next_range.end, updated.find("x = 1").unwrap() + 5);
        assert!(!next_reversed);

        // Toggling again with the preserved selection uncomments and restores the exact range.
        let (restored, restored_range, restored_reversed) =
            apply_single(&updated, next_range, next_reversed, "//");
        assert_eq!(restored, text);
        assert_eq!(restored_range, start..end);
        assert!(!restored_reversed);
    }

    #[test]
    fn selection_ending_at_column_zero_excludes_trailing_line_and_preserves_selection() {
        let text = "    sig a\n    sig b\n    sig c\n";
        let line2_start = text.find("    sig c").unwrap();
        let (updated, next_range, next_reversed) = apply_single(text, 0..line2_start, false, "//");

        assert_eq!(updated, "    // sig a\n    // sig b\n    sig c\n");
        assert_eq!(next_range, 0..updated.find("    sig c").unwrap());
        assert!(!next_reversed);

        let (restored, restored_range, _) = apply_single(&updated, next_range, false, "//");
        assert_eq!(restored, text);
        assert_eq!(restored_range, 0..line2_start);

        // Unindented lines starting at column 0 also keep the selection anchored at column 0.
        let unindented = "sig a\nsig b\nsig c\n";
        let unindented_line2 = unindented.find("sig c").unwrap();
        let (commented, commented_range, _) =
            apply_single(unindented, 0..unindented_line2, false, "//");
        assert_eq!(commented, "// sig a\n// sig b\nsig c\n");
        assert_eq!(commented_range, 0..commented.find("sig c").unwrap());
        let (uncommented, uncommented_range, _) =
            apply_single(&commented, commented_range, false, "//");
        assert_eq!(uncommented, unindented);
        assert_eq!(uncommented_range, 0..unindented_line2);
    }

    #[test]
    fn reversed_multi_line_selection_preserves_direction_and_caret_position() {
        let text = "    sig a\n    sig b\n    sig c\n";
        let start = 4; // col 4 on line 0
        let end = text.find("sig b").unwrap() + 5;
        let (updated, next_range, next_reversed) = apply_single(text, start..end, true, "//");

        assert_eq!(updated, "    // sig a\n    // sig b\n    sig c\n");
        assert_eq!(next_range.start, updated.find("sig a").unwrap());
        assert_eq!(next_range.end, updated.find("sig b").unwrap() + 5);
        assert!(next_reversed);

        let (restored, restored_range, restored_reversed) =
            apply_single(&updated, next_range, next_reversed, "//");
        assert_eq!(restored, text);
        assert_eq!(restored_range, start..end);
        assert!(restored_reversed);
    }

    #[test]
    fn single_line_selection_preserves_selection_without_advancing_caret() {
        let text = "    sig a\n    sig b\n";
        let start = text.find("sig a").unwrap();
        let end = start + 5;
        let (commented, commented_range, reversed) = apply_single(text, start..end, false, "//");

        assert_eq!(commented, "    // sig a\n    sig b\n");
        assert_eq!(&commented[commented_range.clone()], "sig a");
        assert!(!reversed);

        let (uncommented, uncommented_range, _) =
            apply_single(&commented, commented_range, reversed, "//");
        assert_eq!(uncommented, text);
        assert_eq!(uncommented_range, start..end);
    }

    #[test]
    fn toggling_commented_lines_uncomments_and_round_trips_indentation() {
        let original = "    always {\n        sig x\n\n        x = 1\n    }\n";
        let end = original.len(); // ends at col 0 of trailing empty line -> lines 0..=4
        let (commented, commented_range, _) = apply_single(original, 0..end, false, "//");
        assert_eq!(
            commented,
            "    // always {\n    //     sig x\n\n    //     x = 1\n    // }\n"
        );
        assert_eq!(commented_range, 0..commented.len());

        let (uncommented, restored_range, _) =
            apply_single(&commented, commented_range, false, "//");
        assert_eq!(uncommented, original);
        assert_eq!(restored_range, 0..original.len());
    }

    #[test]
    fn mixed_commented_and_uncommented_selection_comments_all_then_uncomments() {
        let text = "    // sig a\n    sig b\n    sig c\n";
        let end = text.find("    sig c").unwrap();
        let (commented, commented_range, _) = apply_single(text, 0..end, false, "//");
        assert_eq!(commented, "    // // sig a\n    // sig b\n    sig c\n");
        assert_eq!(commented_range, 0..commented.find("    sig c").unwrap());

        let (restored, restored_range, _) = apply_single(&commented, commented_range, false, "//");
        assert_eq!(restored, text);
        assert_eq!(restored_range, 0..end);
    }

    #[test]
    fn single_blank_line_comments_and_uncomments_cleanly() {
        let text = "    \nnext\n";
        let (commented, next_range, _) = apply_single(text, 4..4, false, "//");
        assert_eq!(commented, "    // \nnext\n");
        let expected = commented.find("next").unwrap() + 4;
        assert_eq!(next_range, expected..expected);

        let (uncommented, next_range2, _) = apply_single(&commented, 4..4, false, "//");
        assert_eq!(uncommented, text);
        let expected2 = uncommented.find("next").unwrap() + 4;
        assert_eq!(next_range2, expected2..expected2);
    }

    #[test]
    fn last_line_without_trailing_newline_stays_on_last_line() {
        let text = "sig a\nsig b";
        let cursor = text.find("sig b").unwrap() + 2; // "si|g b"
        let (commented, next_range, _) = apply_single(text, cursor..cursor, false, "//");
        assert_eq!(commented, "sig a\n// sig b");
        assert_eq!(next_range.start, next_range.end);
        assert_eq!(&commented[next_range.start..next_range.start + 1], "g");

        let (uncommented, restored_range, _) = apply_single(&commented, next_range, false, "//");
        assert_eq!(uncommented, text);
        assert_eq!(restored_range, cursor..cursor);
    }

    #[test]
    fn preserves_crlf_line_endings_and_unicode_boundaries() {
        let text = "    // 😀\r\n    sig x\r\n    🚀 next\r\n";
        let start = text.find("sig x").unwrap();
        let (updated, next_range, _) = apply_single(text, start..start, false, "//");
        assert_eq!(updated, "    // 😀\r\n    // sig x\r\n    🚀 next\r\n");
        let expected = updated.find("🚀").unwrap();
        assert_eq!(next_range, expected..expected);
    }

    #[test]
    fn hash_prefix_comments_and_uncomments_python_lines() {
        let text = "def test():\n    x = 1\n    y = 2\n";
        let start = text.find("x = 1").unwrap();
        let (commented, next_range, _) = apply_single(text, start..start, false, "#");
        assert_eq!(commented, "def test():\n    # x = 1\n    y = 2\n");
        let expected = commented.find("y = 2").unwrap();
        assert_eq!(next_range, expected..expected);

        let comment_pos = commented.find("# x = 1").unwrap();
        let (uncommented, _, _) = apply_single(&commented, comment_pos..comment_pos, false, "#");
        assert_eq!(uncommented, text);
    }

    #[test]
    fn multi_cursor_on_multiple_lines_keeps_carets_and_same_line_advances() {
        let text = "a\nb\nc\nd\n";
        let edit =
            compute_toggle_line_comment(text, &[(0..0, false), (4..4, false)], "//").unwrap();
        let mut updated = String::new();
        updated.push_str(&text[..edit.replace_range.start]);
        updated.push_str(&edit.replacement);
        updated.push_str(&text[edit.replace_range.end..]);

        assert_eq!(updated, "// a\nb\n// c\nd\n");
        let a_pos = updated.find('a').unwrap();
        let c_pos = updated.find('c').unwrap();
        assert_eq!(
            edit.new_selections,
            vec![(a_pos..a_pos, false), (c_pos..c_pos, false)]
        );

        // Toggling again with the preserved multi-cursors restores text and cursor positions.
        let uncomment_edit =
            compute_toggle_line_comment(&updated, &edit.new_selections, "//").unwrap();
        let mut restored = String::new();
        restored.push_str(&updated[..uncomment_edit.replace_range.start]);
        restored.push_str(&uncomment_edit.replacement);
        restored.push_str(&updated[uncomment_edit.replace_range.end..]);
        assert_eq!(restored, text);
        assert_eq!(
            uncomment_edit.new_selections,
            vec![(0..0, false), (4..4, false)]
        );

        // Two cursors on the same single line comment it once and advance down to the next line.
        let same_line =
            compute_toggle_line_comment("hello\nworld\n", &[(1..1, false), (4..4, false)], "//")
                .unwrap();
        assert_eq!(same_line.replacement, "// hello");
        assert_eq!(
            same_line.new_selections,
            vec![(10..10, false), (13..13, false)]
        );
    }
}
