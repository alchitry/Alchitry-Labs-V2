mod line_index;
mod render;

use std::{collections::HashSet, path::Path};

use text_size::TextRange;

pub use line_index::LineIndex;
pub use render::{render_rich, render_short};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Origin {
    LucidSyntax,
    LucidSemantic,
    SystemVerilog,
    Constraint,
    Project,
    Translator,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Label {
    pub file: FileId,
    pub range: TextRange,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub message: String,
    pub file: FileId,
    pub range: TextRange,
    pub labels: Vec<Label>,
    pub notes: Vec<String>,
    pub origin: Origin,
}

pub fn sort_and_dedup<F, P>(diagnostics: &mut Vec<Diagnostic>, path_of: F)
where
    F: Fn(FileId) -> P,
    P: AsRef<Path>,
{
    let mut keyed: Vec<_> = diagnostics
        .drain(..)
        .map(|diagnostic| {
            let path = path_of(diagnostic.file).as_ref().to_path_buf();
            (path, diagnostic)
        })
        .collect();
    keyed.sort_by(|(left_path, left), (right_path, right)| {
        left_path
            .cmp(right_path)
            .then_with(|| left.range.start().cmp(&right.range.start()))
            .then_with(|| left.severity.cmp(&right.severity))
            .then_with(|| left.code.cmp(right.code))
    });

    let mut seen = HashSet::new();
    diagnostics.extend(
        keyed
            .into_iter()
            .map(|(_, diagnostic)| diagnostic)
            .filter(|diagnostic| seen.insert(diagnostic.clone())),
    );
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use text_size::{TextRange, TextSize};

    use super::{Diagnostic, FileId, Label, Origin, Severity, sort_and_dedup};

    fn diagnostic(file: FileId, start: u32, severity: Severity, code: &'static str) -> Diagnostic {
        Diagnostic {
            severity,
            code,
            message: format!("{code} message"),
            file,
            range: TextRange::new(TextSize::from(start), TextSize::from(start + 1)),
            labels: Vec::<Label>::new(),
            notes: Vec::new(),
            origin: Origin::LucidSyntax,
        }
    }

    #[test]
    fn sort_uses_path_offset_severity_and_code_then_removes_exact_duplicates() {
        let mut diagnostics = vec![
            diagnostic(FileId(2), 1, Severity::Error, "L0002"),
            diagnostic(FileId(1), 8, Severity::Warning, "L0003"),
            diagnostic(FileId(1), 2, Severity::Warning, "L0003"),
            diagnostic(FileId(1), 2, Severity::Error, "L0002"),
            diagnostic(FileId(1), 2, Severity::Error, "L0001"),
            diagnostic(FileId(1), 2, Severity::Error, "L0001"),
        ];
        sort_and_dedup(&mut diagnostics, |file| match file {
            FileId(1) => Path::new("b.luc"),
            _ => Path::new("a.luc"),
        });

        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| (diagnostic.file, diagnostic.range.start(), diagnostic.code))
                .collect::<Vec<_>>(),
            [
                (FileId(2), TextSize::from(1), "L0002"),
                (FileId(1), TextSize::from(2), "L0001"),
                (FileId(1), TextSize::from(2), "L0002"),
                (FileId(1), TextSize::from(2), "L0003"),
                (FileId(1), TextSize::from(8), "L0003"),
            ]
        );
    }

    #[test]
    fn severity_as_str_and_sort_order_cover_error_warning_and_info() {
        assert_eq!(Severity::Error.as_str(), "error");
        assert_eq!(Severity::Warning.as_str(), "warning");
        assert_eq!(Severity::Info.as_str(), "info");

        let mut diagnostics = vec![
            diagnostic(FileId(1), 0, Severity::Info, "L0001"),
            diagnostic(FileId(1), 0, Severity::Warning, "L0001"),
            diagnostic(FileId(1), 0, Severity::Error, "L0001"),
        ];
        sort_and_dedup(&mut diagnostics, |_| Path::new("a.luc"));

        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.severity)
                .collect::<Vec<_>>(),
            [Severity::Error, Severity::Warning, Severity::Info]
        );
    }

    #[test]
    fn sort_and_dedup_preserves_non_exact_duplicates() {
        let base = diagnostic(FileId(1), 4, Severity::Error, "L0001");

        let mut diff_message = base.clone();
        diff_message.message = "different message".to_owned();

        let mut diff_end = base.clone();
        diff_end.range = TextRange::new(TextSize::from(4), TextSize::from(8));

        let mut diff_labels = base.clone();
        diff_labels.labels.push(Label {
            file: FileId(1),
            range: TextRange::new(TextSize::from(0), TextSize::from(1)),
            message: "related".to_owned(),
        });

        let mut diff_notes = base.clone();
        diff_notes.notes.push("hint".to_owned());

        let mut diff_origin = base.clone();
        diff_origin.origin = Origin::LucidSemantic;

        let mut diagnostics = vec![
            base.clone(),
            diff_message,
            diff_end,
            diff_labels,
            diff_notes,
            diff_origin,
            base,
        ];
        sort_and_dedup(&mut diagnostics, |_| Path::new("a.luc"));

        assert_eq!(diagnostics.len(), 6);
    }

    #[test]
    fn sort_and_dedup_handles_empty_slice() {
        let mut diagnostics = Vec::new();
        sort_and_dedup(&mut diagnostics, |_| Path::new("a.luc"));
        assert!(diagnostics.is_empty());
    }
}
