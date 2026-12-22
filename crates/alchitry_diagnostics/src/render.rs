use std::path::Path;

use crate::{Diagnostic, LineIndex};

pub fn render_short(diagnostic: &Diagnostic, path: &Path, index: &LineIndex) -> String {
    let (line, column) = index.line_col(diagnostic.range.start());
    format!(
        "{}:{line}:{column}: {}[{}]: {}",
        path.display(),
        diagnostic.severity.as_str(),
        diagnostic.code,
        diagnostic.message
    )
}

pub fn render_rich(diagnostic: &Diagnostic, path: &Path, text: &str, index: &LineIndex) -> String {
    let short = render_short(diagnostic, path, index);
    let (line, column) = index.line_col(diagnostic.range.start());
    let source_line = index.line_text(line).unwrap_or_default();
    let relative_start_byte = column.saturating_sub(1).min(source_line.len());
    let visual_start = source_line
        .get(..relative_start_byte)
        .map(str::chars)
        .map(Iterator::count)
        .unwrap_or_default();
    let range_end = usize::from(diagnostic.range.end()).min(text.len());
    let relative_end = range_end
        .saturating_sub(index.line_range(line).map_or(0, |range| range.start))
        .min(source_line.len());
    let caret_width = source_line
        .get(relative_start_byte.min(relative_end)..relative_end.max(relative_start_byte))
        .map(str::chars)
        .map(Iterator::count)
        .unwrap_or_default()
        .max(1);
    let mut output = format!(
        "{short}\n  |\n{line:>3} | {source_line}\n  | {}{}",
        " ".repeat(visual_start),
        "^".repeat(caret_width)
    );

    for label in &diagnostic.labels {
        output.push_str("\n  = label: ");
        output.push_str(&label.message);
    }
    for note in &diagnostic.notes {
        output.push_str("\n  = note: ");
        output.push_str(note);
    }
    output
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use text_size::{TextRange, TextSize};

    use crate::{Diagnostic, FileId, Label, LineIndex, Origin, Severity};

    use super::{render_rich, render_short};

    fn sample() -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            code: "L0001",
            message: "expected expression".to_owned(),
            file: FileId(0),
            range: TextRange::new(TextSize::from(6), TextSize::from(7)),
            labels: vec![Label {
                file: FileId(0),
                range: TextRange::new(TextSize::from(0), TextSize::from(1)),
                message: "previous declaration".to_owned(),
            }],
            notes: vec!["check this expression".to_owned()],
            origin: Origin::LucidSyntax,
        }
    }

    #[test]
    fn renders_short_diagnostics_with_one_based_positions() {
        let text = "module\n  x";
        let index = LineIndex::new(text);
        assert_eq!(
            render_short(&sample(), Path::new("src/main.luc"), &index),
            "src/main.luc:1:7: error[L0001]: expected expression"
        );
    }

    #[test]
    fn renders_snippet_labels_and_notes() {
        let text = "module\n  x";
        let index = LineIndex::new(text);
        let rendered = render_rich(&sample(), Path::new("src/main.luc"), text, &index);
        assert!(rendered.contains("1 | module"));
        assert!(rendered.contains("      ^"));
        assert!(rendered.contains("label: previous declaration"));
        assert!(rendered.contains("note: check this expression"));
    }

    #[test]
    fn renders_diagnostics_on_subsequent_lines_with_multi_char_zero_width_multiline_and_oob_spans()
    {
        let text = "line1\n  alpha beta\nline3";
        let index = LineIndex::new(text);

        let alpha_start = text.find("alpha").unwrap() as u32;
        let mut multi_char = sample();
        multi_char.labels.clear();
        multi_char.notes.clear();
        multi_char.range =
            TextRange::new(TextSize::from(alpha_start), TextSize::from(alpha_start + 5));
        let rendered = render_rich(&multi_char, Path::new("a.luc"), text, &index);
        assert_eq!(
            rendered,
            "a.luc:2:3: error[L0001]: expected expression\n  |\n  2 |   alpha beta\n  |   ^^^^^"
        );

        let mut zero_width = multi_char.clone();
        zero_width.range = TextRange::empty(TextSize::from(alpha_start));
        let rendered = render_rich(&zero_width, Path::new("a.luc"), text, &index);
        assert!(rendered.ends_with("\n  |   ^"), "{rendered}");

        let mut multi_line = multi_char.clone();
        multi_line.range = TextRange::new(
            TextSize::from(alpha_start),
            TextSize::from(text.len() as u32),
        );
        let rendered = render_rich(&multi_line, Path::new("a.luc"), text, &index);
        assert!(rendered.ends_with("\n  |   ^^^^^^^^^^"), "{rendered}");

        let mut oob = multi_char;
        oob.range = TextRange::new(TextSize::from(200), TextSize::from(250));
        let rendered = render_rich(&oob, Path::new("a.luc"), text, &index);
        assert!(rendered.contains("a.luc:3:6: error[L0001]"), "{rendered}");
        assert!(rendered.ends_with("\n  |      ^"), "{rendered}");
    }

    #[test]
    fn aligns_rich_carets_by_character_count_with_multibyte_utf8() {
        let text = "aé😀bc";
        let index = LineIndex::new(text);
        let emoji_start = text.find('😀').unwrap() as u32;
        let b_end = (text.find('b').unwrap() + 1) as u32;
        let mut diagnostic = sample();
        diagnostic.labels.clear();
        diagnostic.notes.clear();
        diagnostic.range = TextRange::new(TextSize::from(emoji_start), TextSize::from(b_end));

        let rendered = render_rich(&diagnostic, Path::new("utf8.luc"), text, &index);
        assert!(rendered.ends_with("\n  1 | aé😀bc\n  |   ^^"), "{rendered}");
    }

    #[test]
    fn renders_warning_and_info_severities_and_empty_or_multiple_annotations() {
        let text = "sig a";
        let index = LineIndex::new(text);

        let mut warning = sample();
        warning.severity = Severity::Warning;
        warning.range = TextRange::new(TextSize::from(0), TextSize::from(3));
        warning.labels.clear();
        warning.notes.clear();
        let rendered_warn = render_rich(&warning, Path::new("w.luc"), text, &index);
        assert!(rendered_warn.starts_with("w.luc:1:1: warning[L0001]:"));
        assert!(!rendered_warn.contains("label:"));
        assert!(!rendered_warn.contains("note:"));

        let mut info = warning;
        info.severity = Severity::Info;
        info.labels = vec![
            Label {
                file: FileId(0),
                range: TextRange::new(TextSize::from(0), TextSize::from(1)),
                message: "first label".to_owned(),
            },
            Label {
                file: FileId(0),
                range: TextRange::new(TextSize::from(1), TextSize::from(2)),
                message: "second label".to_owned(),
            },
        ];
        info.notes = vec!["first note".to_owned(), "second note".to_owned()];
        let rendered_info = render_rich(&info, Path::new("i.luc"), text, &index);
        assert!(rendered_info.starts_with("i.luc:1:1: info[L0001]:"));
        assert!(rendered_info.contains("\n  = label: first label\n  = label: second label"));
        assert!(rendered_info.contains("\n  = note: first note\n  = note: second note"));
    }

    #[test]
    fn pads_multi_digit_line_numbers() {
        let mut text = "\n".repeat(99);
        let offset = text.len() as u32;
        text.push_str("sig x");
        let index = LineIndex::new(&text);

        let mut line12 = sample();
        line12.range = TextRange::new(TextSize::from(11), TextSize::from(11));
        line12.labels.clear();
        line12.notes.clear();
        let rendered_12 = render_rich(&line12, Path::new("pad.luc"), &text, &index);
        assert!(rendered_12.contains("\n 12 | \n"), "{rendered_12}");

        let mut line100 = line12;
        line100.range = TextRange::new(TextSize::from(offset), TextSize::from(offset + 3));
        let rendered_100 = render_rich(&line100, Path::new("pad.luc"), &text, &index);
        assert!(rendered_100.contains("\n100 | sig x\n"), "{rendered_100}");
    }
}
