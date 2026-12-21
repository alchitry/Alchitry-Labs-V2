use std::ops::Range;

use gpui_kit::{Hsla, base::input::DisplayMap};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MinimapLineRun {
    pub(crate) start: f64,
    pub(crate) end: f64,
    pub(crate) color: Hsla,
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MinimapModel {
    pub(crate) rows: Vec<Vec<MinimapLineRun>>,
    line_rows: Vec<usize>,
}

#[cfg(test)]
impl MinimapModel {
    pub(crate) fn row_for_line(&self, line: usize) -> usize {
        self.line_rows
            .get(line)
            .copied()
            .unwrap_or_else(|| self.rows.len().saturating_sub(1))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct MinimapSource {
    pub(super) revision: u64,
    pub(super) text: String,
    pub(super) spans: Vec<(Range<usize>, Hsla)>,
    pub(super) line_ranges: Vec<Range<usize>>,
    pub(super) foreground: Hsla,
}

impl MinimapSource {
    pub(super) fn new(
        revision: u64,
        text: String,
        spans: Vec<(Range<usize>, Hsla)>,
        foreground: Hsla,
    ) -> Self {
        let line_ranges = compute_line_ranges(&text);
        Self {
            revision,
            text,
            spans,
            line_ranges,
            foreground,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct MinimapRowsKey {
    pub(super) revision: u64,
    pub(super) foreground: [u32; 4],
    pub(super) use_display_map: bool,
    pub(super) display_map_version: usize,
    pub(super) display_row_count: usize,
}

pub(super) fn hsla_bits(color: Hsla) -> [u32; 4] {
    [
        color.h.to_bits(),
        color.s.to_bits(),
        color.l.to_bits(),
        color.a.to_bits(),
    ]
}

pub(super) fn compute_row_runs(
    row: usize,
    source: &MinimapSource,
    display_map: &DisplayMap,
    use_display_map: bool,
    span_index: &mut usize,
    last_byte_offset: &mut usize,
) -> Vec<MinimapLineRun> {
    let range = if use_display_map {
        display_row_range(row, source, display_map)
            .unwrap_or_else(|| source.line_ranges.get(row).cloned())
    } else {
        source.line_ranges.get(row).cloned()
    };
    let Some(range) = range.filter(|range| !range.is_empty()) else {
        return Vec::new();
    };
    let Some(row_text) = source.text.get(range.clone()) else {
        return Vec::new();
    };
    if range.start < *last_byte_offset {
        *span_index = source
            .spans
            .partition_point(|(span, _)| span.end <= range.start);
    }
    *last_byte_offset = range.start;
    build_row_runs(
        row_text,
        range.start,
        &source.spans,
        span_index,
        source.foreground,
    )
}

pub(super) fn compute_line_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            ranges.push(start..index);
            start = index + 1;
        }
    }
    ranges.push(start..text.len());
    ranges
}

pub(super) fn build_row_runs(
    row_text: &str,
    row_start: usize,
    spans: &[(Range<usize>, Hsla)],
    span_index: &mut usize,
    foreground: Hsla,
) -> Vec<MinimapLineRun> {
    let mut runs = Vec::new();
    let mut column = 0usize;
    let mut previous: Option<(usize, usize, Hsla)> = None;
    for (row_byte_offset, character) in row_text.char_indices() {
        let byte_offset = row_start + row_byte_offset;
        if character == '\t' {
            column = ((column / 4) + 1) * 4;
            continue;
        }
        if character.is_whitespace() {
            column += 1;
            continue;
        }
        while *span_index < spans.len() && spans[*span_index].0.end <= byte_offset {
            *span_index += 1;
        }
        let color = spans
            .get(*span_index)
            .filter(|(range, _)| range.start <= byte_offset && byte_offset < range.end)
            .map_or(foreground, |(_, color)| *color);
        match previous.take() {
            Some((start, end, previous_color)) if previous_color == color && end == column => {
                previous = Some((start, column + 1, previous_color));
            }
            Some((start, end, previous_color)) => {
                runs.push(MinimapLineRun {
                    start: start as f64,
                    end: end as f64,
                    color: previous_color,
                });
                previous = Some((column, column + 1, color));
            }
            None => previous = Some((column, column + 1, color)),
        }
        column += 1;
    }
    if let Some((start, end, color)) = previous {
        runs.push(MinimapLineRun {
            start: start as f64,
            end: end as f64,
            color,
        });
    }
    runs
}

#[cfg(test)]
pub(super) fn build_minimap_model(
    text: &str,
    spans: &[(Range<usize>, Hsla)],
    foreground: Hsla,
    row_ranges: &[Option<Range<usize>>],
    line_rows: Vec<usize>,
) -> MinimapModel {
    let mut rows = vec![Vec::new(); row_ranges.len()];
    let mut span_index = 0;

    for (row_index, range) in row_ranges.iter().enumerate() {
        let Some(range) = range else {
            continue;
        };
        let Some(row_text) = text.get(range.clone()) else {
            continue;
        };
        rows[row_index] = build_row_runs(row_text, range.start, spans, &mut span_index, foreground);
    }

    MinimapModel { rows, line_rows }
}

pub(super) fn display_row_range(
    row: usize,
    source: &MinimapSource,
    display_map: &DisplayMap,
) -> Option<Option<Range<usize>>> {
    let display_row_count = display_map.display_row_count();
    if display_row_count == 0 || row >= display_row_count {
        return None;
    }
    if display_map.is_spacer_row(row) {
        return Some(None);
    }

    let line = display_map.display_row_to_buffer_line(row);
    let line_range = source.line_ranges.get(line)?;
    let start = display_map.display_row_column_to_offset(row, 0);
    if start < line_range.start || start > line_range.end || start > source.text.len() {
        return None;
    }
    let end = display_map.display_row_column_to_offset(row, line_range.end - start);
    if end < start || end > line_range.end || end > source.text.len() {
        return None;
    }
    Some(Some(start..end))
}

pub(super) fn minimap_run_span(
    start_col: f64,
    end_col: f64,
    char_advance: f64,
    scale: f64,
    scroll_x: f64,
    content_left: f64,
    content_right: f64,
) -> Option<(f64, f64)> {
    let start = content_left + (start_col * char_advance + scroll_x) * scale;
    let end = content_left + (end_col * char_advance + scroll_x) * scale;
    let clipped_start = start.max(content_left);
    let clipped_end = end.min(content_right);
    (clipped_end > clipped_start).then_some((clipped_start, clipped_end))
}
