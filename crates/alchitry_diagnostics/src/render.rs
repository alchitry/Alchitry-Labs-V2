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
}
