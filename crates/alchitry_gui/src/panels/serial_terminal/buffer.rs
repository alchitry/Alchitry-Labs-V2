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
                self.row = self.row.saturating_add(count);
                self.ensure_row();
            }
            'C' => {
                self.column = self.column.saturating_add(count);
                self.pad_to_column(self.column);
            }
            'D' => self.column = self.column.saturating_sub(count),
            'G' | '`' => {
                self.column = first.saturating_sub(1);
                self.pad_to_column(self.column);
            }
            'd' => {
                self.row = first.saturating_sub(1);
                self.ensure_row();
            }
            'H' | 'f' => {
                self.row = first.saturating_sub(1);
                self.column = params.get(1).copied().unwrap_or(0).saturating_sub(1);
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
}
