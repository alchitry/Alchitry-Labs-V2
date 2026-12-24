use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_STORED_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DisplayMode {
    #[default]
    Ascii,
    Hex,
    HexAscii,
}

impl DisplayMode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ascii => "ASCII",
            Self::Hex => "Hex",
            Self::HexAscii => "Hex + ASCII",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ByteDirection {
    Rx,
    Tx,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Timestamp {
    pub(crate) hours: u8,
    pub(crate) minutes: u8,
    pub(crate) seconds: u8,
    pub(crate) millis: u16,
}

impl Timestamp {
    pub(crate) fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }

    pub(crate) fn from_system_time(time: SystemTime) -> Self {
        Self::from_system_time_in_tz(time, &jiff::tz::TimeZone::system())
    }

    pub(crate) fn from_system_time_in_tz(time: SystemTime, tz: &jiff::tz::TimeZone) -> Self {
        if let Ok(ts) = jiff::Timestamp::try_from(time) {
            let dt = tz.to_datetime(ts);
            return Self {
                hours: dt.hour() as u8,
                minutes: dt.minute() as u8,
                seconds: dt.second() as u8,
                millis: dt.millisecond() as u16,
            };
        }
        let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
        let secs_in_day = (duration.as_secs() % 86_400) as u32;
        Self {
            hours: (secs_in_day / 3_600) as u8,
            minutes: ((secs_in_day % 3_600) / 60) as u8,
            seconds: (secs_in_day % 60) as u8,
            millis: duration.subsec_millis() as u16,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_hms_millis(hours: u8, minutes: u8, seconds: u8, millis: u16) -> Self {
        Self {
            hours: hours % 24,
            minutes: minutes % 60,
            seconds: seconds % 60,
            millis: millis % 1000,
        }
    }

    pub(crate) fn format_bracketed(self) -> String {
        format!(
            "[{:02}:{:02}:{:02}.{:03}]",
            self.hours, self.minutes, self.seconds, self.millis
        )
    }
}

/// Returns `true` when the editor is scrollable and the viewport is scrolled away from the bottom.
pub(crate) fn is_scrolled_above_bottom(
    viewport_height: f64,
    content_height: f64,
    scroll_y: f64,
) -> bool {
    viewport_height > 0.0
        && content_height > viewport_height
        && (-scroll_y + viewport_height + 4.0) < content_height
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ByteChunk {
    pub(crate) timestamp: Timestamp,
    pub(crate) direction: ByteDirection,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SerialLogBuffer {
    chunks: Vec<ByteChunk>,
    total_bytes: usize,
    ascii: TerminalBuffer,
    pending_utf8: Vec<u8>,
}

impl SerialLogBuffer {
    pub(crate) fn push_rx(&mut self, bytes: &[u8], timestamp: Timestamp) {
        self.push_chunk(bytes, timestamp, ByteDirection::Rx);
    }

    pub(crate) fn push_tx(&mut self, bytes: &[u8], timestamp: Timestamp) {
        self.push_chunk(bytes, timestamp, ByteDirection::Tx);
    }

    pub(crate) fn push_chunk(
        &mut self,
        bytes: &[u8],
        timestamp: Timestamp,
        direction: ByteDirection,
    ) {
        if bytes.is_empty() {
            return;
        }
        self.chunks.push(ByteChunk {
            timestamp,
            direction,
            bytes: bytes.to_vec(),
        });
        self.total_bytes = self.total_bytes.saturating_add(bytes.len());
        if self.total_bytes > MAX_STORED_BYTES {
            let mut trimmed = false;
            while self.total_bytes > MAX_STORED_BYTES && self.chunks.len() > 1 {
                let removed = self.chunks.remove(0);
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes.len());
                trimmed = true;
            }
            if trimmed {
                self.rebuild_ascii();
                return;
            }
        }
        feed_utf8_bytes_with_meta(
            &mut self.pending_utf8,
            &mut self.ascii,
            bytes,
            Some((timestamp, direction)),
        );
    }

    pub(crate) fn clear(&mut self) {
        self.chunks.clear();
        self.total_bytes = 0;
        self.ascii.clear();
        self.pending_utf8.clear();
    }

    pub(crate) fn format(&self, mode: DisplayMode, show_timestamps: bool) -> (String, usize) {
        match mode {
            DisplayMode::Ascii => (
                self.ascii.render_text(show_timestamps),
                self.ascii.render_cursor_offset(show_timestamps),
            ),
            DisplayMode::Hex => {
                let text = format_hex(&self.chunks, show_timestamps);
                let len = text.len();
                (text, len)
            }
            DisplayMode::HexAscii => {
                let text = format_hex_ascii(&self.chunks, show_timestamps);
                let len = text.len();
                (text, len)
            }
        }
    }

    fn rebuild_ascii(&mut self) {
        self.ascii.clear();
        self.pending_utf8.clear();
        for chunk in &self.chunks {
            feed_utf8_bytes_with_meta(
                &mut self.pending_utf8,
                &mut self.ascii,
                &chunk.bytes,
                Some((chunk.timestamp, chunk.direction)),
            );
        }
    }
}

fn direction_prefix(direction: ByteDirection) -> &'static str {
    match direction {
        ByteDirection::Rx => "",
        ByteDirection::Tx => "> ",
    }
}

fn format_hex(chunks: &[ByteChunk], show_timestamps: bool) -> String {
    if chunks.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    if show_timestamps {
        for chunk in chunks {
            let ts = chunk.timestamp.format_bracketed();
            let dir = direction_prefix(chunk.direction);
            for row in chunk.bytes.chunks(16) {
                let mut line = format!("{ts} {dir}");
                append_hex_bytes(&mut line, row);
                lines.push(line);
            }
        }
    } else {
        let mut run_direction: Option<ByteDirection> = None;
        let mut run_bytes: Vec<u8> = Vec::new();
        let flush_run =
            |lines: &mut Vec<String>, direction: Option<ByteDirection>, bytes: &mut Vec<u8>| {
                if bytes.is_empty() {
                    return;
                }
                let dir = direction.map_or("", direction_prefix);
                for row in bytes.chunks(16) {
                    let mut line = String::from(dir);
                    append_hex_bytes(&mut line, row);
                    lines.push(line);
                }
                bytes.clear();
            };
        for chunk in chunks {
            if run_direction.is_some() && run_direction != Some(chunk.direction) {
                flush_run(&mut lines, run_direction, &mut run_bytes);
            }
            run_direction = Some(chunk.direction);
            run_bytes.extend_from_slice(&chunk.bytes);
        }
        flush_run(&mut lines, run_direction, &mut run_bytes);
    }
    lines.join("\n")
}

fn append_hex_bytes(out: &mut String, bytes: &[u8]) {
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{byte:02X}");
    }
}

fn format_hex_ascii(chunks: &[ByteChunk], show_timestamps: bool) -> String {
    if chunks.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    let mut offset: usize = 0;
    if show_timestamps {
        for chunk in chunks {
            let ts = chunk.timestamp.format_bracketed();
            let dir = direction_prefix(chunk.direction);
            for row in chunk.bytes.chunks(16) {
                let mut line = format!("{ts} {dir}");
                append_hex_ascii_row(&mut line, offset, row);
                lines.push(line);
                offset += row.len();
            }
        }
    } else {
        let mut run_direction: Option<ByteDirection> = None;
        let mut run_bytes: Vec<u8> = Vec::new();
        let flush_run = |lines: &mut Vec<String>,
                         offset: &mut usize,
                         direction: Option<ByteDirection>,
                         bytes: &mut Vec<u8>| {
            if bytes.is_empty() {
                return;
            }
            let dir = direction.map_or("", direction_prefix);
            for row in bytes.chunks(16) {
                let mut line = String::from(dir);
                append_hex_ascii_row(&mut line, *offset, row);
                lines.push(line);
                *offset += row.len();
            }
            bytes.clear();
        };
        for chunk in chunks {
            if run_direction.is_some() && run_direction != Some(chunk.direction) {
                flush_run(&mut lines, &mut offset, run_direction, &mut run_bytes);
            }
            run_direction = Some(chunk.direction);
            run_bytes.extend_from_slice(&chunk.bytes);
        }
        flush_run(&mut lines, &mut offset, run_direction, &mut run_bytes);
    }
    lines.join("\n")
}

fn append_hex_ascii_row(out: &mut String, offset: usize, row: &[u8]) {
    let _ = write!(out, "{offset:08X}  ");
    for index in 0..16 {
        if index == 8 {
            out.push(' ');
        }
        if let Some(byte) = row.get(index) {
            let _ = write!(out, "{byte:02X}");
        } else {
            out.push_str("  ");
        }
        if index < 15 {
            out.push(' ');
        }
    }
    out.push_str("  |");
    for &byte in row {
        if (0x20..=0x7E).contains(&byte) {
            out.push(byte as char);
        } else {
            out.push('.');
        }
    }
    out.push('|');
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TerminalBuffer {
    lines: Vec<String>,
    line_meta: Vec<Option<(Timestamp, ByteDirection)>>,
    current_meta: Option<(Timestamp, ByteDirection)>,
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
    #[cfg(test)]
    pub(crate) fn feed(&mut self, text: &str) {
        self.feed_with_meta(text, None);
    }

    pub(crate) fn feed_with_meta(&mut self, text: &str, meta: Option<(Timestamp, ByteDirection)>) {
        self.current_meta = meta;
        for ch in text.chars() {
            self.feed_char(ch);
        }
        self.current_meta = None;
    }

    #[cfg(test)]
    pub(crate) fn text(&self) -> String {
        self.render_text(false)
    }

    pub(crate) fn render_text(&self, show_timestamps: bool) -> String {
        let mut out = String::new();
        for (index, line) in self.lines.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            self.append_line_prefix(&mut out, index, show_timestamps);
            out.push_str(line);
        }
        out
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub(crate) fn cursor_offset(&self) -> usize {
        self.render_cursor_offset(false)
    }

    pub(crate) fn render_cursor_offset(&self, show_timestamps: bool) -> usize {
        let mut offset = 0;
        let clamped_row = self.row.min(self.lines.len());
        for index in 0..clamped_row {
            offset += self.line_prefix_len(index, show_timestamps);
            offset += self.lines[index].len();
        }
        offset += self.row.min(self.lines.len().saturating_sub(1));
        if let Some(line) = self.lines.get(self.row) {
            offset += self.line_prefix_len(self.row, show_timestamps);
            offset += byte_offset_for_column(line, self.column);
        }
        offset
    }

    fn append_line_prefix(&self, out: &mut String, index: usize, show_timestamps: bool) {
        let Some((timestamp, direction)) = self.line_meta.get(index).copied().flatten() else {
            return;
        };
        if show_timestamps {
            out.push_str(&timestamp.format_bracketed());
            out.push(' ');
        }
        out.push_str(direction_prefix(direction));
    }

    fn line_prefix_len(&self, index: usize, show_timestamps: bool) -> usize {
        let Some((_, direction)) = self.line_meta.get(index).copied().flatten() else {
            return 0;
        };
        let ts_len = if show_timestamps {
            // "[HH:MM:SS.mmm] " is always 15 ASCII bytes.
            15
        } else {
            0
        };
        ts_len + direction_prefix(direction).len()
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
        if self.line_meta[self.row].is_none() {
            self.line_meta[self.row] = self.current_meta;
        }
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
            self.line_meta.push(None);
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
            2 => {
                line.clear();
                self.line_meta[self.row] = None;
            }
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
                for meta in &mut self.line_meta[..self.row] {
                    *meta = None;
                }
                let line = &mut self.lines[self.row];
                let end = byte_offset_for_column(line, self.column.saturating_add(1));
                line.replace_range(..end, &" ".repeat(self.column.saturating_add(1)));
            }
            2 => {
                self.lines.clear();
                self.lines.push(String::new());
                self.line_meta.clear();
                self.line_meta.push(None);
                self.row = 0;
                self.column = 0;
            }
            _ => {
                let line = &mut self.lines[self.row];
                line.truncate(byte_offset_for_column(line, self.column));
                self.lines.truncate(self.row + 1);
                self.line_meta.truncate(self.row + 1);
            }
        }
    }
}

fn byte_offset_for_column(text: &str, column: usize) -> usize {
    text.char_indices()
        .nth(column)
        .map_or(text.len(), |(offset, _)| offset)
}

#[cfg(test)]
pub(super) fn feed_utf8_bytes(pending: &mut Vec<u8>, buffer: &mut TerminalBuffer, bytes: &[u8]) {
    feed_utf8_bytes_with_meta(pending, buffer, bytes, None);
}

pub(super) fn feed_utf8_bytes_with_meta(
    pending: &mut Vec<u8>,
    buffer: &mut TerminalBuffer,
    bytes: &[u8],
    meta: Option<(Timestamp, ByteDirection)>,
) {
    pending.extend_from_slice(bytes);
    loop {
        match std::str::from_utf8(pending) {
            Ok(text) => {
                buffer.feed_with_meta(text, meta);
                pending.clear();
                break;
            }
            Err(error) => {
                let valid_up_to = error.valid_up_to();
                let invalid_len = error.error_len();
                if valid_up_to > 0 {
                    let text = String::from_utf8_lossy(&pending[..valid_up_to]);
                    buffer.feed_with_meta(&text, meta);
                    pending.drain(..valid_up_to);
                }
                match invalid_len {
                    Some(invalid_len) => {
                        buffer.feed_with_meta("\u{fffd}", meta);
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
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::{
        DisplayMode, SerialLogBuffer, TerminalBuffer, Timestamp, feed_utf8_bytes,
        is_scrolled_above_bottom,
    };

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

    #[test]
    fn hex_and_hex_ascii_modes_format_16_byte_rows_and_printable_columns() {
        let mut log = SerialLogBuffer::default();
        let t1 = Timestamp::from_hms_millis(9, 4, 5, 7);
        log.push_rx(b"Hello, World!\r\n\x00\x01\x7f", t1);

        let (hex, _) = log.format(DisplayMode::Hex, false);
        assert_eq!(
            hex,
            "48 65 6C 6C 6F 2C 20 57 6F 72 6C 64 21 0D 0A 00\n01 7F"
        );

        let (hex_ascii, _) = log.format(DisplayMode::HexAscii, false);
        assert_eq!(
            hex_ascii,
            concat!(
                "00000000  48 65 6C 6C 6F 2C 20 57  6F 72 6C 64 21 0D 0A 00  |Hello, World!...|\n",
                "00000010  01 7F                                             |..|"
            )
        );
    }

    #[test]
    fn timestamps_and_local_echo_format_consistently_across_all_display_modes() {
        let mut log = SerialLogBuffer::default();
        let t1 = Timestamp::from_hms_millis(14, 5, 9, 42);
        let t2 = Timestamp::from_hms_millis(14, 5, 10, 123);

        log.push_tx(b"AT\n", t1);
        log.push_rx(b"OK\n", t2);

        let (ascii_plain, _) = log.format(DisplayMode::Ascii, false);
        assert_eq!(ascii_plain, "> AT\nOK\n");

        let (ascii_ts, cursor_ts) = log.format(DisplayMode::Ascii, true);
        assert_eq!(ascii_ts, "[14:05:09.042] > AT\n[14:05:10.123] OK\n");
        assert_eq!(cursor_ts, ascii_ts.len());

        let (hex_plain, _) = log.format(DisplayMode::Hex, false);
        assert_eq!(hex_plain, "> 41 54 0A\n4F 4B 0A");

        let (hex_ts, _) = log.format(DisplayMode::Hex, true);
        assert_eq!(hex_ts, "[14:05:09.042] > 41 54 0A\n[14:05:10.123] 4F 4B 0A");

        let (hex_ascii_ts, _) = log.format(DisplayMode::HexAscii, true);
        assert_eq!(
            hex_ascii_ts,
            concat!(
                "[14:05:09.042] > 00000000  41 54 0A                                          |AT.|\n",
                "[14:05:10.123] 00000003  4F 4B 0A                                          |OK.|"
            )
        );
    }

    #[test]
    fn timestamps_adjust_for_positive_negative_fractional_and_dst_timezones() {
        // 2026-01-15T02:30:45.678Z (winter: PST is UTC-8, JST is UTC+9, IST is UTC+5:30).
        let winter_utc = UNIX_EPOCH + Duration::new(1_768_444_245, 678_000_000);
        // 2026-07-15T02:30:45.678Z (summer: PDT is UTC-7).
        let summer_utc = UNIX_EPOCH + Duration::new(1_784_082_645, 678_000_000);

        let utc = jiff::tz::TimeZone::UTC;
        assert_eq!(
            Timestamp::from_system_time_in_tz(winter_utc, &utc).format_bracketed(),
            "[02:30:45.678]"
        );

        let la = jiff::tz::TimeZone::get("America/Los_Angeles").unwrap();
        // UTC 02:30 -> previous day 18:30 PST (-08:00) in winter, 19:30 PDT (-07:00) in summer.
        assert_eq!(
            Timestamp::from_system_time_in_tz(winter_utc, &la).format_bracketed(),
            "[18:30:45.678]"
        );
        assert_eq!(
            Timestamp::from_system_time_in_tz(summer_utc, &la).format_bracketed(),
            "[19:30:45.678]"
        );

        let tokyo = jiff::tz::TimeZone::get("Asia/Tokyo").unwrap();
        assert_eq!(
            Timestamp::from_system_time_in_tz(winter_utc, &tokyo).format_bracketed(),
            "[11:30:45.678]"
        );

        let kolkata = jiff::tz::TimeZone::get("Asia/Kolkata").unwrap();
        assert_eq!(
            Timestamp::from_system_time_in_tz(winter_utc, &kolkata).format_bracketed(),
            "[08:00:45.678]"
        );

        // `from_system_time` delegates to the local system timezone.
        let now = SystemTime::now();
        assert_eq!(
            Timestamp::from_system_time(now),
            Timestamp::from_system_time_in_tz(now, &jiff::tz::TimeZone::system())
        );
    }

    #[test]
    fn auto_scroll_pause_detection_checks_scrollable_distance_from_bottom() {
        // Non-scrollable content never pauses auto-scroll.
        assert!(!is_scrolled_above_bottom(200.0, 150.0, 0.0));
        // Zero viewport height (not yet laid out) never pauses auto-scroll.
        assert!(!is_scrolled_above_bottom(0.0, 500.0, 0.0));
        // At bottom (-scroll_y + viewport >= content) does not pause.
        assert!(!is_scrolled_above_bottom(200.0, 500.0, -300.0));
        assert!(!is_scrolled_above_bottom(200.0, 500.0, -297.0));
        // Scrolled up meaningfully pauses auto-scroll.
        assert!(is_scrolled_above_bottom(200.0, 500.0, -100.0));
        assert!(is_scrolled_above_bottom(200.0, 500.0, 0.0));
    }
}
