use alchitry_project::{ConstraintFormat, Language};

pub(crate) fn minimal_text_edit(
    current: &str,
    updated: &str,
) -> Option<(std::ops::Range<usize>, String)> {
    if current == updated {
        return None;
    }
    let mut prefix = current
        .bytes()
        .zip(updated.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while prefix > 0 && (!current.is_char_boundary(prefix) || !updated.is_char_boundary(prefix)) {
        prefix -= 1;
    }
    let mut current_end = current.len();
    let mut updated_end = updated.len();
    while current_end > prefix && updated_end > prefix {
        let Some((current_start, current_char)) = current[..current_end].char_indices().next_back()
        else {
            break;
        };
        let Some((updated_start, updated_char)) = updated[..updated_end].char_indices().next_back()
        else {
            break;
        };
        if current_char != updated_char {
            break;
        }
        current_end = current_start;
        updated_end = updated_start;
    }
    Some((prefix..current_end, updated[prefix..updated_end].to_owned()))
}

pub(super) fn map_offset_across_format(old: &str, new: &str, offset: usize) -> usize {
    let offset = floor_char_boundary(old, offset.min(old.len()));
    let old_non_whitespace = old.chars().filter(|character| !character.is_whitespace());
    let new_non_whitespace = new.chars().filter(|character| !character.is_whitespace());
    if !old_non_whitespace.eq(new_non_whitespace) {
        return map_offset_through_minimal_edit(old, new, offset);
    }

    let non_whitespace_before = old[..offset]
        .chars()
        .filter(|character| !character.is_whitespace())
        .count();
    let line_start = old[..offset].rfind('\n').map_or(0, |newline| newline + 1);
    let line_end = old[offset..]
        .find('\n')
        .map_or(old.len(), |newline| offset + newline);
    if old[line_start..offset]
        .chars()
        .any(|character| !character.is_whitespace())
        && old[offset..line_end].chars().all(char::is_whitespace)
    {
        return new
            .char_indices()
            .filter(|(_, character)| !character.is_whitespace())
            .nth(non_whitespace_before.saturating_sub(1))
            .map_or(new.len(), |(start, character)| start + character.len_utf8());
    }

    new.char_indices()
        .filter(|(_, character)| !character.is_whitespace())
        .nth(non_whitespace_before)
        .map_or(new.len(), |(start, _)| start)
}

pub(crate) fn map_offset_across_edit(
    changed: &std::ops::Range<usize>,
    replacement_len: usize,
    new: &str,
    offset: usize,
) -> usize {
    let mapped = if offset <= changed.start {
        offset
    } else if offset >= changed.end {
        offset
            .saturating_sub(changed.end - changed.start)
            .saturating_add(replacement_len)
    } else {
        changed.start + (offset - changed.start).min(replacement_len)
    };
    floor_char_boundary(new, mapped.min(new.len()))
}

fn map_offset_through_minimal_edit(old: &str, new: &str, offset: usize) -> usize {
    let Some((changed, replacement)) = minimal_text_edit(old, new) else {
        return offset.min(new.len());
    };
    map_offset_across_edit(&changed, replacement.len(), new, offset)
}

fn floor_char_boundary(text: &str, mut offset: usize) -> usize {
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

pub(super) fn editor_language(language: Language) -> &'static str {
    match language {
        Language::Lucid => "lucid",
        Language::SystemVerilog | Language::SystemVerilogHeader => "systemverilog",
        Language::Python => "python",
        Language::Acf | Language::NativeConstraint(ConstraintFormat::Acf) => "acf",
        Language::NativeConstraint(ConstraintFormat::Xdc) => "xdc",
        Language::NativeConstraint(ConstraintFormat::Pcf) => "pcf",
        Language::NativeConstraint(ConstraintFormat::Sdc) => "sdc",
        Language::Xci => "text",
        Language::Alp => "json",
    }
}

pub(super) fn word_at_offset(text: &str, offset: usize) -> Option<&str> {
    let offset = floor_char_boundary(text, offset.min(text.len()));
    let bytes = text.as_bytes();
    if offset == bytes.len() || !is_module_name_byte(bytes[offset]) {
        return None;
    }
    let mut start = offset;
    while start > 0 && is_module_name_byte(bytes[start - 1]) {
        start -= 1;
    }
    let mut end = offset;
    while end < bytes.len() && is_module_name_byte(bytes[end]) {
        end += 1;
    }
    Some(&text[start..end])
}

fn is_module_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

#[cfg(test)]
mod tests {
    use super::{map_offset_across_format, minimal_text_edit, word_at_offset};

    #[test]
    fn editor_context_word_is_taken_at_the_requested_offset() {
        let text = "module counter {}\nmodule other {}";

        assert_eq!(
            word_at_offset(text, text.find("counter").unwrap() + 3),
            Some("counter")
        );
        assert_eq!(
            word_at_offset(text, text.find("module").unwrap() + 2),
            Some("module")
        );
        assert_eq!(
            word_at_offset(text, text.find("counter").unwrap() - 1),
            None
        );
    }

    #[test]
    fn formatted_offsets_follow_identifiers_across_indentation() {
        let old = "module top {\nsig value = 1;\n}";
        let new = "module top {\n    sig value = 1;\n}";
        let old_offset = old.find("value").unwrap() + 2;
        let new_offset = map_offset_across_format(old, new, old_offset);

        assert_eq!(&new[new_offset..new_offset + 1], "l");
        assert_eq!(new_offset, new.find("value").unwrap() + 2);
    }

    #[test]
    fn formatted_offsets_in_leading_whitespace_move_before_the_token() {
        let old = "module top {\n  sig value = 1;\n}";
        let new = "module top {\n    sig value = 1;\n}";
        let mapped = map_offset_across_format(old, new, old.find("sig").unwrap() - 1);

        assert_eq!(mapped, new.find("sig").unwrap());
    }

    #[test]
    fn formatted_offsets_in_trailing_whitespace_stay_after_the_line_token() {
        let old = "sig value   \nnext";
        let new = "sig value\nnext";
        let mapped = map_offset_across_format(old, new, old.find("   ").unwrap() + 2);

        assert_eq!(mapped, new.find('\n').unwrap());
    }

    #[test]
    fn formatted_offsets_preserve_selection_and_unicode_boundaries() {
        let old = "😀\n    signal_name";
        let new = "😀\nsignal_name";
        let selection = old.find("signal").unwrap() + 2..old.find("signal").unwrap() + 8;
        let mapped = map_offset_across_format(old, new, selection.start)
            ..map_offset_across_format(old, new, selection.end);

        assert!(new.is_char_boundary(mapped.start));
        assert!(new.is_char_boundary(mapped.end));
        assert_eq!(&new[mapped], "gnal_n");
    }

    #[test]
    fn formatted_offsets_at_end_of_text_remain_at_the_end() {
        let old = "😀\n  ";
        let new = "😀\n";

        assert_eq!(map_offset_across_format(old, new, old.len()), new.len());
    }

    #[test]
    fn formatted_offset_falls_back_to_minimal_edit_for_changed_tokens() {
        let old = "sig value = 1;";
        let new = "sig other = 1;";
        let mapped = map_offset_across_format(old, new, old.find(" =").unwrap());

        assert_eq!(&new[mapped..mapped + 2], " =");
    }

    #[test]
    fn minimal_editor_sync_edits_preserve_unicode_boundaries() {
        let current = "before 😀 after";
        let updated = "before 🚀 after";
        let (range, replacement) = minimal_text_edit(current, updated).unwrap();
        assert!(current.is_char_boundary(range.start));
        assert!(current.is_char_boundary(range.end));
        assert_eq!(
            format!(
                "{}{}{}",
                &current[..range.start],
                replacement,
                &current[range.end..]
            ),
            updated
        );

        let (range, replacement) = minimal_text_edit("same", "same text").unwrap();
        assert_eq!(range, 4..4);
        assert_eq!(replacement, " text");
    }
}
