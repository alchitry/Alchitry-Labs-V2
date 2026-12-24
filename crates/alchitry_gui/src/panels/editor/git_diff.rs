use std::ops::Range;

use gpui_kit::{
    App, Hsla,
    base::input::{GutterDecoration, OverviewRulerDecoration, OverviewRulerLane},
    component::ActiveTheme,
};

use crate::services::git::{GitLineChange, GitLineChangeKind};

/// Builds editor gutter bar decorations and left-lane overview ruler marks from
/// line-level Git diff changes.
pub(super) fn build_git_decorations(
    text: &str,
    changes: &[GitLineChange],
    cx: &App,
) -> (Vec<GutterDecoration>, Vec<OverviewRulerDecoration>) {
    if changes.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let theme = cx.theme();
    let line_starts = compute_line_starts(text);
    let mut gutter = Vec::with_capacity(changes.len());
    let mut overview = Vec::with_capacity(changes.len());

    for change in changes {
        let color = git_change_color(change.kind, theme.success, theme.info, theme.danger);
        let range = change_byte_range(text, &line_starts, change);
        gutter.push(GutterDecoration::new(range.clone()).with_color(color));
        overview.push(
            OverviewRulerDecoration::new(range)
                .with_lane(OverviewRulerLane::Left)
                .with_color(color),
        );
    }

    (gutter, overview)
}

fn git_change_color(kind: GitLineChangeKind, added: Hsla, modified: Hsla, deleted: Hsla) -> Hsla {
    match kind {
        GitLineChangeKind::Added => added,
        GitLineChangeKind::Modified => modified,
        GitLineChangeKind::Deleted => deleted,
    }
}

fn compute_line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, byte) in text.bytes().enumerate() {
        if byte == b'\n' && idx + 1 < text.len() {
            starts.push(idx + 1);
        }
    }
    starts
}

fn change_byte_range(text: &str, line_starts: &[usize], change: &GitLineChange) -> Range<usize> {
    let len = text.len();
    match change.kind {
        GitLineChangeKind::Deleted => {
            let offset = line_starts
                .get(change.start_line)
                .copied()
                .unwrap_or(len)
                .min(len);
            offset..offset
        }
        GitLineChangeKind::Added | GitLineChangeKind::Modified => {
            let start = line_starts
                .get(change.start_line)
                .copied()
                .unwrap_or(len)
                .min(len);
            let end = line_starts
                .get(change.end_line)
                .copied()
                .unwrap_or(len)
                .min(len);
            if end > start {
                start..end
            } else {
                start..start
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{change_byte_range, compute_line_starts};
    use crate::services::git::{GitLineChange, GitLineChangeKind};

    #[test]
    fn line_changes_map_to_expected_byte_ranges() {
        let text = "line0\nline1\nline2\n";
        let starts = compute_line_starts(text);
        assert_eq!(starts, vec![0, 6, 12]);

        let modified = change_byte_range(
            text,
            &starts,
            &GitLineChange {
                kind: GitLineChangeKind::Modified,
                start_line: 1,
                end_line: 2,
            },
        );
        assert_eq!(modified, 6..12);

        let deleted_mid = change_byte_range(
            text,
            &starts,
            &GitLineChange {
                kind: GitLineChangeKind::Deleted,
                start_line: 2,
                end_line: 2,
            },
        );
        assert_eq!(deleted_mid, 12..12);

        let deleted_eof = change_byte_range(
            text,
            &starts,
            &GitLineChange {
                kind: GitLineChangeKind::Deleted,
                start_line: 3,
                end_line: 3,
            },
        );
        assert_eq!(deleted_eof, text.len()..text.len());
    }
}
