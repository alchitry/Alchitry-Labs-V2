use std::ops::Range;

use text_size::TextSize;

#[derive(Clone, Debug)]
pub struct LineIndex {
    text: String,
    starts: Vec<usize>,
    ends: Vec<usize>,
}

impl LineIndex {
    pub fn new(text: &str) -> Self {
        let mut starts = vec![0];
        let mut ends = Vec::new();
        for (offset, byte) in text.bytes().enumerate() {
            if byte == b'\n' {
                ends.push(if offset > 0 && text.as_bytes()[offset - 1] == b'\r' {
                    offset - 1
                } else {
                    offset
                });
                starts.push(offset + 1);
            }
        }
        ends.push(text.len());

        Self {
            text: text.to_owned(),
            starts,
            ends,
        }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Returns one-based line and UTF-8 byte column coordinates.
    pub fn line_col(&self, offset: TextSize) -> (usize, usize) {
        let offset = self.normalized_offset(offset);
        let line = self.line_for_offset(offset);
        let column_offset = offset
            .min(self.ends[line])
            .saturating_sub(self.starts[line]);
        (line + 1, column_offset + 1)
    }

    /// Returns zero-based line and UTF-16 code-unit column coordinates, as used by LSP.
    pub fn line_col_utf16(&self, offset: TextSize) -> (usize, usize) {
        let offset = self.normalized_offset(offset);
        let line = self.line_for_offset(offset);
        let end = offset.min(self.ends[line]);
        let content = self.text.get(self.starts[line]..end).unwrap_or_default();
        (line, content.encode_utf16().count())
    }

    pub fn offset_utf16(&self, line: usize, column: usize) -> Option<TextSize> {
        let start = *self.starts.get(line)?;
        let end = *self.ends.get(line)?;
        let content = self.text.get(start..end)?;
        let mut units = 0;
        for (byte_offset, character) in content.char_indices() {
            if units == column {
                return Some(TextSize::from((start + byte_offset) as u32));
            }
            let next_units = units + character.len_utf16();
            if column < next_units {
                return Some(TextSize::from((start + byte_offset) as u32));
            }
            units = next_units;
            if units == column {
                return Some(TextSize::from(
                    (start + byte_offset + character.len_utf8()) as u32,
                ));
            }
        }
        Some(TextSize::from(end as u32))
    }

    pub fn line_range(&self, one_based_line: usize) -> Option<Range<usize>> {
        let line = one_based_line.checked_sub(1)?;
        Some(*self.starts.get(line)?..*self.ends.get(line)?)
    }

    pub fn line_text(&self, one_based_line: usize) -> Option<&str> {
        let range = self.line_range(one_based_line)?;
        self.text.get(range)
    }

    fn normalized_offset(&self, offset: TextSize) -> usize {
        let mut offset = usize::from(offset).min(self.text.len());
        while !self.text.is_char_boundary(offset) {
            offset -= 1;
        }
        offset
    }

    fn line_for_offset(&self, offset: usize) -> usize {
        self.starts
            .partition_point(|start| *start <= offset)
            .saturating_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use text_size::TextSize;

    use super::LineIndex;

    #[test]
    fn handles_utf8_and_utf16_columns() {
        let index = LineIndex::new("aé😀\nz");
        assert_eq!(index.line_col(TextSize::from(7)), (1, 8));
        assert_eq!(index.line_col_utf16(TextSize::from(7)), (0, 4));
        assert_eq!(index.line_col(TextSize::from(8)), (2, 1));
        assert_eq!(index.line_col_utf16(TextSize::from(8)), (1, 0));
    }

    #[test]
    fn handles_crlf_empty_lines_and_clamped_offsets() {
        let index = LineIndex::new("a\r\n\r\nz");
        assert_eq!(index.line_count(), 3);
        assert_eq!(index.line_col(TextSize::from(2)), (1, 2));
        assert_eq!(index.line_col(TextSize::from(3)), (2, 1));
        assert_eq!(index.line_text(2), Some(""));
        assert_eq!(index.line_col(TextSize::from(100)), (3, 2));
    }

    #[test]
    fn rounds_offsets_inside_utf8_characters_back_to_a_boundary() {
        let index = LineIndex::new("éx");
        assert_eq!(index.line_col(TextSize::from(1)), (1, 1));
    }

    #[test]
    fn maps_utf16_positions_to_byte_offsets_and_clamps_surrogate_pairs() {
        let index = LineIndex::new("a😀é\r\nz");
        assert_eq!(index.offset_utf16(0, 0), Some(TextSize::from(0)));
        assert_eq!(index.offset_utf16(0, 1), Some(TextSize::from(1)));
        assert_eq!(index.offset_utf16(0, 2), Some(TextSize::from(1)));
        assert_eq!(index.offset_utf16(0, 3), Some(TextSize::from(5)));
        assert_eq!(index.offset_utf16(0, 4), Some(TextSize::from(7)));
        assert_eq!(index.offset_utf16(0, 100), Some(TextSize::from(7)));
        assert_eq!(index.offset_utf16(2, 0), None);
        assert_eq!(index.offset_utf16(1, 0), Some(TextSize::from(9)));
    }
}
