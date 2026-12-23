#[derive(Clone, Debug, Default)]
pub(crate) struct TerminalBuffer {
    lines: Vec<String>,
    row: usize,
    column: usize,
    parser: ParserState,
}

#[derive(Clone, Debug, Default)]
enum ParserState {
    #[default]
    Normal,
    Escape,
    Csi(String),
}

impl TerminalBuffer {
    pub(crate) fn feed(&mut self, text: &str) {
        for ch in text.chars() {
            self.feed_char(ch);
        }
    }

    pub(crate) fn text(&self) -> String {
        self.lines.join("\n")
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn cursor_offset(&self) -> usize {
        let mut offset = self.lines[..self.row.min(self.lines.len())]
            .iter()
            .map(String::len)
            .sum::<usize>();
        offset += self.row.min(self.lines.len().saturating_sub(1));
        if let Some(line) = self.lines.get(self.row) {
            offset += byte_offset_for_column(line, self.column);
        }
        offset
    }

    fn feed_char(&mut self, ch: char) {
        match std::mem::take(&mut self.parser) {
            ParserState::Normal => match ch {
                '\x1b' => self.parser = ParserState::Escape,
                '\r' => self.column = 0,
                '\n' => {
                    self.row += 1;
                    self.column = 0;
                    self.ensure_row();
                }
                '\x08' | '\x7f' => self.backspace(),
                '\t' => {
                    let next_tab = (self.column / 8 + 1) * 8;
                    self.pad_to_column(next_tab);
                    self.column = next_tab;
                }
                ch if !ch.is_control() => self.write_char(ch),
                _ => {}
            },
            ParserState::Escape => {
                if ch == '[' {
                    self.parser = ParserState::Csi(String::new());
                } else if ch == '\x1b' {
                    self.parser = ParserState::Escape;
                }
            }
            ParserState::Csi(mut sequence) => {
                if ('@'..='~').contains(&ch) {
                    self.apply_csi(&sequence, ch);
                } else if sequence.len() < 64 {
                    sequence.push(ch);
                    self.parser = ParserState::Csi(sequence);
                }
            }
        }
    }

    fn apply_csi(&mut self, params: &str, command: char) {
        const MAX_CSI_ROW: usize = 4096;
        const MAX_CSI_COL: usize = 4096;

        let params = params
            .trim_start_matches(['?', '>', '!'])
            .split(';')
            .map(|part| part.parse::<usize>().unwrap_or(0))
            .collect::<Vec<_>>();
        let first = params.first().copied().unwrap_or(0);
        let count = first.max(1);
        match command {
            'A' => self.row = self.row.saturating_sub(count),
            'B' => {
                self.row = self.row.saturating_add(count).min(MAX_CSI_ROW);
                self.ensure_row();
            }
            'C' => {
                self.column = self.column.saturating_add(count).min(MAX_CSI_COL);
                self.pad_to_column(self.column);
            }
            'D' => self.column = self.column.saturating_sub(count),
            'G' | '`' => {
                self.column = first.saturating_sub(1).min(MAX_CSI_COL);
                self.pad_to_column(self.column);
            }
            'd' => {
                self.row = first.saturating_sub(1).min(MAX_CSI_ROW);
                self.ensure_row();
            }
            'H' | 'f' => {
                self.row = first.saturating_sub(1).min(MAX_CSI_ROW);
                self.column = params
                    .get(1)
                    .copied()
                    .unwrap_or(0)
                    .saturating_sub(1)
                    .min(MAX_CSI_COL);
                self.ensure_row();
                self.pad_to_column(self.column);
            }
            'K' => self.erase_line(first),
            'J' => self.erase_display(first),
            // SGR and other CSI commands don't affect the displayed text.
            _ => {}
        }
    }

    fn write_char(&mut self, ch: char) {
        self.ensure_row();
        self.pad_to_column(self.column);
        let line = &mut self.lines[self.row];
        let start = byte_offset_for_column(line, self.column);
        let end = byte_offset_for_column(line, self.column.saturating_add(1));
        if start < line.len() {
            line.replace_range(start..end, &ch.to_string());
        } else {
            line.push(ch);
        }
        self.column += 1;
    }

    fn backspace(&mut self) {
        if self.column == 0 {
            return;
        }
        self.ensure_row();
        self.column -= 1;
        let line = &mut self.lines[self.row];
        let start = byte_offset_for_column(line, self.column);
        let end = byte_offset_for_column(line, self.column + 1);
        if start < line.len() {
            line.replace_range(start..end, "");
        }
    }

    fn ensure_row(&mut self) {
        while self.lines.len() <= self.row {
            self.lines.push(String::new());
        }
    }

    fn pad_to_column(&mut self, column: usize) {
        self.ensure_row();
        let line = &mut self.lines[self.row];
        let len = line.chars().count();
        if len < column {
            line.extend(std::iter::repeat_n(' ', column - len));
        }
    }

    fn erase_line(&mut self, mode: usize) {
        self.ensure_row();
        let line = &mut self.lines[self.row];
        let start = byte_offset_for_column(line, self.column);
        match mode {
            1 => {
                let end = byte_offset_for_column(line, self.column.saturating_add(1));
                line.replace_range(..end, &" ".repeat(self.column.saturating_add(1)));
            }
            2 => line.clear(),
            _ => line.truncate(start),
        }
    }

    fn erase_display(&mut self, mode: usize) {
        self.ensure_row();
        match mode {
            1 => {
                for line in &mut self.lines[..self.row] {
                    line.clear();
                }
                let line = &mut self.lines[self.row];
                let end = byte_offset_for_column(line, self.column.saturating_add(1));
                line.replace_range(..end, &" ".repeat(self.column.saturating_add(1)));
            }
            2 => {
                self.lines.clear();
                self.lines.push(String::new());
                self.row = 0;
                self.column = 0;
            }
            _ => {
                let line = &mut self.lines[self.row];
                line.truncate(byte_offset_for_column(line, self.column));
                self.lines.truncate(self.row + 1);
            }
        }
    }
}

fn byte_offset_for_column(text: &str, column: usize) -> usize {
    text.char_indices()
        .nth(column)
        .map_or(text.len(), |(offset, _)| offset)
}

pub(super) fn feed_utf8_bytes(pending: &mut Vec<u8>, buffer: &mut TerminalBuffer, bytes: &[u8]) {
    pending.extend_from_slice(bytes);
    loop {
        match std::str::from_utf8(pending) {
            Ok(text) => {
                buffer.feed(text);
                pending.clear();
                break;
            }
            Err(error) => {
                let valid_up_to = error.valid_up_to();
                let invalid_len = error.error_len();
                if valid_up_to > 0 {
                    let text = String::from_utf8_lossy(&pending[..valid_up_to]);
                    buffer.feed(&text);
                    pending.drain(..valid_up_to);
                }
                match invalid_len {
                    Some(invalid_len) => {
                        buffer.feed("\u{fffd}");
                        pending.drain(..invalid_len);
                    }
                    None => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{TerminalBuffer, feed_utf8_bytes};

    #[test]
    fn appends_and_overwrites_from_carriage_return() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("hello");
        terminal.feed("\rY");
        assert_eq!(terminal.text(), "Yello");
        assert_eq!(terminal.cursor_offset(), 1);
    }

    #[test]
    fn clear_resets_text_cursor_and_parser() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("hello\nworld\x1b[");
        terminal.clear();
        assert_eq!(terminal.text(), "");
        assert_eq!(terminal.cursor_offset(), 0);
        terminal.feed("2Jok");
        assert_eq!(terminal.text(), "2Jok");
        assert_eq!(terminal.cursor_offset(), 4);
    }

    #[test]
    fn backspace_deletes_the_previous_character() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("abc\x08");
        assert_eq!(terminal.text(), "ab");
        terminal.feed("\x08 \x08");
        assert_eq!(terminal.text(), "a");

        let mut terminal = TerminalBuffer::default();
        terminal.feed("abc\x08 \x08");
        assert_eq!(terminal.text(), "ab");
    }

    #[test]
    fn line_feed_creates_a_line_at_end_and_in_the_middle() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("first\nsecond");
        assert_eq!(terminal.text(), "first\nsecond");

        let mut terminal = TerminalBuffer::default();
        terminal.feed("abc\r\x1b[2C\nX");
        assert_eq!(terminal.text(), "abc\nX");
    }

    #[test]
    fn cursor_movement_and_absolute_positioning_work() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("one\ntwo\x1b[A\x1b[2D!");
        assert_eq!(terminal.text(), "o!e\ntwo");
        assert_eq!(terminal.cursor_offset(), 2);

        terminal.feed("\x1b[2;4H?");
        assert_eq!(terminal.text(), "o!e\ntwo?");
        assert_eq!(terminal.cursor_offset(), 8);

        terminal.feed("\x1b[A\x1b[B");
        assert_eq!(terminal.cursor_offset(), 8);
    }

    #[test]
    fn erase_line_and_screen_commands_work() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("abcdef\r\x1b[3C\x1b[K");
        assert_eq!(terminal.text(), "abc");

        terminal.feed("\nsecond\x1b[2J");
        assert_eq!(terminal.text(), "");
        assert_eq!(terminal.cursor_offset(), 0);
    }

    #[test]
    fn ignores_sgr_and_accepts_split_escape_sequences() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("\x1b[31");
        terminal.feed("mred\x1b[0m");
        assert_eq!(terminal.text(), "red");
    }

    #[test]
    fn utf8_characters_are_overwritten_and_counted_as_characters() {
        let mut terminal = TerminalBuffer::default();
        terminal.feed("a😀c\rZ");
        assert_eq!(terminal.text(), "Z😀c");
        assert_eq!(terminal.cursor_offset(), 1);
    }

    #[test]
    fn utf8_characters_split_across_reads_are_buffered() {
        let mut terminal = TerminalBuffer::default();
        let mut pending = Vec::new();
        feed_utf8_bytes(&mut pending, &mut terminal, &[0xf0, 0x9f]);
        assert_eq!(terminal.text(), "");
        assert_eq!(pending, [0xf0, 0x9f]);

        feed_utf8_bytes(&mut pending, &mut terminal, &[0x98, 0x80]);
        assert_eq!(terminal.text(), "😀");
        assert!(pending.is_empty());
    }

    #[test]
    fn tabs_backspace_del_and_csi_positioning_and_erase_modes_work() {
        // Tab advances to next multiple-of-8 stop.
        let mut terminal = TerminalBuffer::default();
        terminal.feed("ab\tX");
        assert_eq!(terminal.text(), "ab      X");
        assert_eq!(terminal.cursor_offset(), 9);

        // Backspace at col 0 is a no-op; 0x7f DEL deletes previous char.
        let mut term_bs = TerminalBuffer::default();
        term_bs.feed("\x08\x7fab\x7f");
        assert_eq!(term_bs.text(), "a");

        // CSI G (column), d (row), f (row;col), and private-mode prefixes (? / > / !).
        let mut term_csi = TerminalBuffer::default();
        term_csi.feed("12345\n67890\x1b[2d\x1b[3GX\x1b[1;2fY\x1b[?25l!");
        assert_eq!(term_csi.text(), "1Y!45\n67X90");

        // erase_line(1) replaces start..=col with spaces; erase_line(2) clears whole line.
        let mut term_el = TerminalBuffer::default();
        term_el.feed("abcdef\x1b[3G\x1b[1K");
        assert_eq!(term_el.text(), "   def");
        term_el.feed("\x1b[2K");
        assert_eq!(term_el.text(), "");

        // erase_display(0) truncates from cursor to end; erase_display(1) clears above and up to cursor.
        let mut term_ed0 = TerminalBuffer::default();
        term_ed0.feed("line1\nline2\nline3\x1b[2;3H\x1b[0J");
        assert_eq!(term_ed0.text(), "line1\nli");

        let mut term_ed1 = TerminalBuffer::default();
        term_ed1.feed("line1\nline2\nline3\x1b[2;3H\x1b[1J");
        assert_eq!(term_ed1.text(), "\n   e2\nline3");
    }

    #[test]
    fn csi_overflow_guard_resets_parser_and_invalid_utf8_emits_replacement() {
        // Overlong CSI (>64 parameter bytes) aborts sequence safely without hanging or panicking.
        let mut terminal = TerminalBuffer::default();
        let long_params = "1".repeat(70);
        terminal.feed(&format!("\x1b[{long_params}ok"));
        assert!(terminal.text().ends_with("ok"), "{}", terminal.text());

        let mut pending = Vec::new();
        let mut utf_term = TerminalBuffer::default();
        feed_utf8_bytes(&mut pending, &mut utf_term, &[b'a', 0xff, b'b']);
        assert_eq!(utf_term.text(), "a\u{fffd}b");
        assert!(pending.is_empty());
    }
}
