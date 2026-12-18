use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use alchitry_boards::Board;
use alchitry_interface::UsbUtil;
use gpui_kit::{
    base::Disableable,
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Editor, EditorState, GutterStyle, Input, InputState, default_context_menu},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder as _,
    *,
};

use super::{WorkspaceShell, editor::minimal_text_edit};

const DEFAULT_BAUD_RATE: u32 = 1_000_000;

actions!(alchitry_serial_terminal, [ClearSerialTerminal]);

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

fn feed_utf8_bytes(pending: &mut Vec<u8>, buffer: &mut TerminalBuffer, bytes: &[u8]) {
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

#[derive(Debug)]
enum SerialEvent {
    Data(Vec<u8>),
    Closed,
    Error(String),
}

struct SerialConnection {
    stop: Arc<AtomicBool>,
    tx: async_channel::Sender<Vec<u8>>,
}

pub(crate) struct SerialTerminalPanel {
    pub(crate) editor: Entity<EditorState>,
    baud_input: Entity<InputState>,
    shell: WeakEntity<WorkspaceShell>,
    devices: Vec<(Board, usize)>,
    selected_device: Option<(Board, usize)>,
    connection: Option<SerialConnection>,
    buffer: TerminalBuffer,
    pending_bytes: Vec<u8>,
    needs_sync: bool,
    status: String,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    pulse: bool,
}

impl EventEmitter<PanelEvent> for SerialTerminalPanel {}

impl Focusable for SerialTerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl BasePanel for SerialTerminalPanel {
    fn panel_name(&self) -> &'static str {
        "SerialTerminalPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }

    fn on_added_to(&mut self, group: WeakEntity<TabGroup>, _: &mut Window, _: &mut Context<Self>) {
        self.tab_group = Some(group);
    }
}

impl Panel for SerialTerminalPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let connected = self.connection.is_some();
        let entity_id = cx.entity_id();
        let hovered = self.title_hovered.clone();
        let shell = self.shell.clone();
        let opacity = if hovered.get() { 1.0 } else { 0.0 };
        div()
            .id("serial-terminal-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.5))
            .when(connected, |this| {
                this.child(
                    div().opacity(if self.pulse { 1.0 } else { 0.35 }).child(
                        Icon::default()
                            .path("alchitry/icons/link.svg")
                            .size_4()
                            .text_color(theme.primary),
                    ),
                )
            })
            .child("Serial Terminal")
            .child(
                div().mr(-rems(0.25)).opacity(opacity).child(
                    Button::new(("close-serial-terminal-tab", entity_id.as_u64()))
                        .icon(IconName::Close)
                        .xsmall()
                        .custom(
                            ButtonCustomVariant::new(cx)
                                .foreground(theme.foreground)
                                .hover_foreground(theme.foreground)
                                .hover(theme.foreground.alpha(0.1))
                                .active(theme.foreground.alpha(0.2)),
                        )
                        .size_5()
                        .p_0()
                        .rounded_full()
                        .tab_stop(false)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            let shell = shell.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.close_serial_terminal(entity_id, window, cx);
                                });
                            });
                            let _ = this;
                        })),
                ),
            )
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl SerialTerminalPanel {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .line_number(false)
                .soft_wrap(true)
                .default_value("");
            editor.set_readonly(true, cx);
            editor
        });
        let baud_input = cx.new(|cx| InputState::new(window, cx).placeholder("Baud rate"));
        baud_input.update(cx, |input, cx| {
            input.set_value(DEFAULT_BAUD_RATE.to_string(), window, cx);
        });
        let mut panel = Self {
            editor,
            baud_input,
            shell,
            devices: Vec::new(),
            selected_device: None,
            connection: None,
            buffer: TerminalBuffer::default(),
            pending_bytes: Vec::new(),
            needs_sync: false,
            status: "Searching for attached boards…".to_owned(),
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            pulse: false,
        };
        panel.refresh_devices(cx);
        panel
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let (sender, receiver) = async_channel::bounded(1);
        thread::spawn(move || {
            let _lock = UsbUtil::lock()
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let _ = sender.send_blocking(UsbUtil::try_detect_attached_boards());
        });
        cx.spawn(async move |_, cx| {
            let Ok(result) = receiver.recv().await else {
                return;
            };
            let _ = panel.update(cx, |panel, cx| {
                match result {
                    Ok(found) => {
                        let mut devices = found
                            .into_iter()
                            .filter_map(|(board, count)| board.map(|board| (board, count)))
                            .flat_map(|(board, count)| (0..count).map(move |index| (board, index)))
                            .collect::<Vec<_>>();
                        devices.sort_by_key(|(board, index)| (board.name(), *index));
                        panel.selected_device = panel
                            .selected_device
                            .filter(|device| devices.contains(device))
                            .or_else(|| devices.first().copied());
                        panel.status = if devices.is_empty() {
                            "No Alchitry boards found".to_owned()
                        } else {
                            format!("{} serial device(s) found", devices.len())
                        };
                        panel.devices = devices;
                    }
                    Err(error) => panel.status = format!("Device scan failed: {error}"),
                }
                cx.notify();
                panel.notify_tab_group(cx);
            });
        })
        .detach();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some((board, index)) = self.selected_device else {
            self.status = "Select a connected board first".to_owned();
            cx.notify();
            return;
        };
        let Some(baud) = self
            .baud_input
            .read(cx)
            .value()
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
        else {
            self.status = "Enter a valid baud rate".to_owned();
            cx.notify();
            return;
        };

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (writer, writes) = async_channel::unbounded();
        let (events, receiver) = async_channel::unbounded();
        thread::spawn(move || serial_worker(board, index, baud, thread_stop, writes, events));
        self.connection = Some(SerialConnection { stop, tx: writer });
        self.status = format!("Connecting to {}…", board.name());
        self.pulse = true;
        self.listen_for_serial_events(receiver, cx);
        self.start_pulse(cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
        self.pulse = false;
        self.status = "Disconnected".to_owned();
        self.notify_tab_group(cx);
        cx.notify();
    }

    fn listen_for_serial_events(
        &self,
        receiver: async_channel::Receiver<SerialEvent>,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(event) = receiver.recv().await {
                let closed = matches!(event, SerialEvent::Closed | SerialEvent::Error(_));
                let result = panel.update(cx, |panel, cx| {
                    match event {
                        SerialEvent::Data(bytes) => panel.feed_bytes(&bytes),
                        SerialEvent::Closed => {
                            panel.connection = None;
                            panel.pulse = false;
                            panel.status = "Disconnected".to_owned();
                            panel.notify_tab_group(cx);
                        }
                        SerialEvent::Error(error) => {
                            if let Some(connection) = panel.connection.take() {
                                connection.stop.store(true, Ordering::Relaxed);
                            }
                            panel.pulse = false;
                            panel.status = format!("Serial connection failed: {error}");
                            panel.notify_tab_group(cx);
                        }
                    }
                    cx.notify();
                });
                if result.is_err() || closed {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_pulse(&self, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(450))
                    .await;
                let Ok(connected) = panel.update(cx, |panel, cx| {
                    if panel.connection.is_none() {
                        false
                    } else {
                        panel.pulse = !panel.pulse;
                        panel.notify_tab_group(cx);
                        cx.notify();
                        true
                    }
                }) else {
                    break;
                };
                if !connected {
                    break;
                }
            }
        })
        .detach();
    }

    fn feed_bytes(&mut self, bytes: &[u8]) {
        self.needs_sync = true;
        feed_utf8_bytes(&mut self.pending_bytes, &mut self.buffer, bytes);
    }

    fn clear_terminal(&mut self, cx: &mut Context<Self>) {
        self.buffer.clear();
        self.pending_bytes.clear();
        self.needs_sync = true;
        cx.notify();
    }

    fn synchronize_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.needs_sync {
            return;
        }
        self.needs_sync = false;
        let updated_text = self.buffer.text();
        let current_text = self.editor.read(cx).value().to_string();
        let cursor = self.buffer.cursor_offset().min(updated_text.len());
        if current_text != updated_text
            && let Some((range, replacement)) = minimal_text_edit(&current_text, &updated_text)
        {
            self.editor.update(cx, |state, cx| {
                let had_selection = state
                    .selections()
                    .iter()
                    .any(|(selection, _)| !selection.is_empty());
                state.set_readonly(false, cx);
                state.replace_text_in_range(Some(range), &replacement, window, cx);
                state.set_readonly(true, cx);
                if !had_selection {
                    state.set_selected_range(cursor..cursor, cx);
                }
                state.set_scroll_y_f64(-1_000_000_000.0, cx);
            });
        } else {
            self.editor.update(cx, |state, cx| {
                let had_selection = state
                    .selections()
                    .iter()
                    .any(|(selection, _)| !selection.is_empty());
                if !had_selection {
                    state.set_selected_range(cursor..cursor, cx);
                }
                state.set_scroll_y_f64(-1_000_000_000.0, cx);
            });
        }
    }

    fn capture_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = &self.connection else {
            return;
        };
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control || keystroke.modifiers.platform {
            return;
        }
        let key = keystroke.key.as_ref();
        let bytes = match key {
            "enter" => Some(vec![b'\n']),
            "backspace" => Some(vec![0x08]),
            "tab" => Some(vec![b'\t']),
            "escape" => Some(vec![0x1b]),
            "up" => Some(b"\x1b[A".to_vec()),
            "down" => Some(b"\x1b[B".to_vec()),
            "right" => Some(b"\x1b[C".to_vec()),
            "left" => Some(b"\x1b[D".to_vec()),
            _ => keystroke
                .key_char
                .as_ref()
                .map(|character| character.as_bytes().to_vec()),
        };
        if let Some(bytes) = bytes {
            let _ = connection.tx.try_send(bytes);
            cx.stop_propagation();
        }
    }

    fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }
}

impl Drop for SerialTerminalPanel {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl Render for SerialTerminalPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.synchronize_editor(window, cx);
        let devices = self.devices.clone();
        let selected = self.selected_device;
        let panel_entity = cx.entity();
        let device_label = selected
            .map(|(board, index)| format!("{} · {}", board.name(), index + 1))
            .unwrap_or_else(|| "No device".to_owned());
        let baud_input = &self.baud_input;
        let editor_state = self.editor.clone();
        let connected = self.connection.is_some();
        let status = self.status.clone();
        let editor = Editor::new(&self.editor)
            .gutter_style(GutterStyle::default())
            .aria_label("Serial terminal output")
            .size_full()
            .bordered(false)
            .appearance(false)
            .readonly(true)
            .context_menu(move |menu, _, cx| {
                let capabilities = editor_state.read(cx).context_menu_capabilities();
                default_context_menu(menu, capabilities)
                    .separator()
                    .menu("Clear All", Box::new(ClearSerialTerminal))
            });
        div()
            .id("serial-terminal-panel")
            .on_action(cx.listener(|panel, _: &ClearSerialTerminal, _, cx| {
                panel.clear_terminal(cx);
            }))
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("serial-device-selector")
                            .label(device_label)
                            .outline()
                            .disabled(connected)
                            .dropdown_menu(move |menu, window, _cx| {
                                let view = panel_entity.clone();
                                let menu = devices.iter().copied().fold(menu, |menu, device| {
                                    let label = format!("{} · {}", device.0.name(), device.1 + 1);
                                    menu.item(
                                        PopupMenuItem::new(label)
                                            .checked(selected == Some(device))
                                            .on_click(window.listener_for(
                                                &view,
                                                move |panel, _, _, cx| {
                                                    panel.selected_device = Some(device);
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                });
                                let view = panel_entity.clone();
                                menu.separator()
                                    .item(PopupMenuItem::new("Refresh").on_click(
                                        window.listener_for(&view, |panel, _, _, cx| {
                                            panel.refresh_devices(cx);
                                        }),
                                    ))
                            }),
                    )
                    .child(
                        div()
                            .w(px(128.))
                            .child(Input::new(baud_input).disabled(connected)),
                    )
                    .child(
                        Button::new("serial-connect-toggle")
                            .icon(Icon::default().path(if connected {
                                "alchitry/icons/link-off.svg"
                            } else {
                                "alchitry/icons/link.svg"
                            }))
                            .label(if connected { "Disconnect" } else { "Connect" })
                            .when(connected, |button| {
                                button.on_click(cx.listener(|panel, _, _, cx| panel.disconnect(cx)))
                            })
                            .when(!connected, |button| {
                                button
                                    .primary()
                                    .on_click(cx.listener(|panel, _, _, cx| panel.connect(cx)))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(status),
                    ),
            )
            .child(
                div()
                    .id("serial-terminal-text")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .capture_key_down(cx.listener(Self::capture_key_down))
                    .child(editor),
            )
    }
}

fn serial_worker(
    board: Board,
    index: usize,
    baud: u32,
    stop: Arc<AtomicBool>,
    writes: async_channel::Receiver<Vec<u8>>,
    events: async_channel::Sender<SerialEvent>,
) {
    let result = (|| -> Result<(), String> {
        let _lock = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut device = UsbUtil::open_serial(board, index)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "Could not open {} serial device {}",
                    board.name(),
                    index + 1
                )
            })?;
        device
            .set_baudrate(baud)
            .map_err(|error| error.to_string())?;
        let mut buffer = [0u8; 1024];
        while !stop.load(Ordering::Relaxed) {
            while let Ok(bytes) = writes.try_recv() {
                let mut offset = 0;
                while offset < bytes.len() {
                    let written = device
                        .write_data(&bytes[offset..])
                        .map_err(|error| error.to_string())?;
                    if written == 0 {
                        thread::sleep(Duration::from_millis(2));
                    } else {
                        offset += written;
                    }
                }
            }
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let count = device
                .read_data(&mut buffer)
                .map_err(|error| error.to_string())?;
            if count > 0 {
                if events
                    .send_blocking(SerialEvent::Data(buffer[..count].to_vec()))
                    .is_err()
                {
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(8));
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = events.send_blocking(SerialEvent::Error(error));
    }
    let _ = events.send_blocking(SerialEvent::Closed);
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
