mod buffer;
mod worker;

use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};
#[cfg(test)]
use std::{cell::RefCell, path::PathBuf};

use alchitry_boards::Board;
#[cfg(not(test))]
use alchitry_interface::UsbUtil;
use gpui_kit::{
    base::{
        Disableable, Selectable, TestSupportExt,
        input::{Escape, Replace, Search},
    },
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{
            Editor, EditorState, GutterStyle, Input, InputState, RopeExt, default_context_menu,
        },
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    panels::editor::minimal_text_edit,
    ui::{EditorSearchBar, fading_tab_close_button, tab_close_button},
    workspace::WorkspaceShell,
};

#[allow(unused_imports)]
pub(crate) use buffer::TerminalBuffer;
#[cfg(test)]
pub(crate) use buffer::{DisplayMode, Timestamp};
#[cfg(not(test))]
use buffer::{DisplayMode, Timestamp};
use buffer::{SerialLogBuffer, is_scrolled_above_bottom};
use worker::{SerialEvent, serial_worker};

const DEFAULT_BAUD_RATE: u32 = 1_000_000;

pub(crate) const SERIAL_TERMINAL_CONTEXT: &str = "SerialTerminal";

actions!(alchitry_serial_terminal, [ClearSerialTerminal]);

#[cfg(test)]
pub(crate) type TestSerialConnectHook = Rc<
    RefCell<
        dyn FnMut(
            Board,
            usize,
            u32,
        ) -> Result<
            (
                async_channel::Sender<Vec<u8>>,
                async_channel::Receiver<SerialEvent>,
            ),
            String,
        >,
    >,
>;

struct SerialConnection {
    id: u64,
    board: Board,
    index: usize,
    baud: u32,
    stop: Arc<AtomicBool>,
    tx: async_channel::Sender<Vec<u8>>,
}

pub(crate) fn export_log_to_path(path: &Path, content: &str) -> std::io::Result<()> {
    std::fs::write(path, content)
}

pub(crate) struct SerialTerminalPanel {
    pub(crate) editor: Entity<EditorState>,
    search_bar: Entity<EditorSearchBar>,
    baud_input: Entity<InputState>,
    shell: WeakEntity<WorkspaceShell>,
    devices: Vec<(Board, usize)>,
    selected_device: Option<(Board, usize)>,
    connection: Option<SerialConnection>,
    next_connection_id: u64,
    #[cfg(not(test))]
    refresh_generation: u64,
    log_buffer: SerialLogBuffer,
    display_mode: DisplayMode,
    show_timestamps: bool,
    local_echo: bool,
    auto_scroll: bool,
    auto_reconnect_on_load: bool,
    paused_for_load: Option<(Board, usize, u32)>,
    needs_sync: bool,
    status: String,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    #[cfg(test)]
    pub(crate) test_export_path: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) test_connect_hook: Option<TestSerialConnectHook>,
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
        let close_visible = hovered.get();
        div()
            .id("serial-terminal-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.5))
            .when(connected, |this| {
                this.child(
                    div()
                        .child(
                            Icon::default()
                                .path("alchitry/icons/link.svg")
                                .size_4()
                                .text_color(theme.primary),
                        )
                        .with_animation(
                            ("serial-link-pulse", entity_id),
                            Animation::new(Duration::from_millis(1800))
                                .repeat()
                                .with_easing(|t| (1.0 - (t * std::f32::consts::TAU).cos()) / 2.0),
                            |icon, t| icon.opacity(0.35 + 0.65 * t),
                        ),
                )
            })
            .child("Serial Terminal")
            .child(fading_tab_close_button(
                ("serial-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-serial-terminal-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_serial_terminal(entity_id, window, cx);
                            });
                        });
                        let _ = this;
                    }),
                ),
            ))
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
                .searchable(false)
                .line_number(false)
                .soft_wrap(true)
                .default_value("");
            editor.set_readonly(true, cx);
            editor
        });
        let search_bar = EditorSearchBar::new(&editor, window, cx);
        let baud_input = cx.new(|cx| InputState::new(window, cx).placeholder("Baud rate"));
        baud_input.update(cx, |input, cx| {
            input.set_value(DEFAULT_BAUD_RATE.to_string(), window, cx);
        });
        let mut panel = Self {
            editor,
            search_bar,
            baud_input,
            shell,
            devices: Vec::new(),
            selected_device: None,
            connection: None,
            next_connection_id: 0,
            #[cfg(not(test))]
            refresh_generation: 0,
            log_buffer: SerialLogBuffer::default(),
            display_mode: DisplayMode::Ascii,
            show_timestamps: false,
            local_echo: false,
            auto_scroll: true,
            auto_reconnect_on_load: true,
            paused_for_load: None,
            needs_sync: false,
            status: "Searching for attached boards…".to_owned(),
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            #[cfg(test)]
            test_export_path: None,
            #[cfg(test)]
            test_connect_hook: None,
        };
        panel.refresh_devices(cx);
        panel
    }

    #[cfg(test)]
    pub(crate) fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    #[cfg(test)]
    pub(crate) fn status_text(&self) -> &str {
        &self.status
    }

    #[cfg(test)]
    pub(crate) fn display_mode(&self) -> DisplayMode {
        self.display_mode
    }

    #[cfg(test)]
    pub(crate) fn show_timestamps(&self) -> bool {
        self.show_timestamps
    }

    #[cfg(test)]
    pub(crate) fn local_echo(&self) -> bool {
        self.local_echo
    }

    #[cfg(test)]
    pub(crate) fn auto_scroll(&self) -> bool {
        self.auto_scroll
    }

    #[cfg(test)]
    pub(crate) fn auto_reconnect_on_load(&self) -> bool {
        self.auto_reconnect_on_load
    }

    #[cfg(test)]
    pub(crate) fn set_selected_device_for_test(
        &mut self,
        device: Option<(Board, usize)>,
        cx: &mut Context<Self>,
    ) {
        self.selected_device = device;
        if let Some(device) = device
            && !self.devices.contains(&device)
        {
            self.devices.push(device);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn feed_rx_for_test(
        &mut self,
        bytes: &[u8],
        timestamp: Timestamp,
        cx: &mut Context<Self>,
    ) {
        self.log_buffer.push_rx(bytes, timestamp);
        self.needs_sync = true;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn connect_for_test(&mut self, cx: &mut Context<Self>) {
        self.connect(cx);
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            if self.test_connect_hook.is_some() {
                return;
            }
            self.devices.clear();
            self.selected_device = None;
            if self.connection.is_none() && self.paused_for_load.is_none() {
                self.status = "No Alchitry boards found".to_owned();
            }
            cx.notify();
            self.notify_tab_group(cx);
        }
        #[cfg(not(test))]
        {
            self.refresh_generation = self.refresh_generation.wrapping_add(1);
            let generation = self.refresh_generation;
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
                    if panel.refresh_generation != generation {
                        return;
                    }
                    match result {
                        Ok(found) => {
                            let devices = collect_detected_devices(found);
                            panel.selected_device = panel
                                .selected_device
                                .filter(|device| devices.contains(device))
                                .or_else(|| devices.first().copied());
                            if panel.connection.is_none() && panel.paused_for_load.is_none() {
                                panel.status = if devices.is_empty() {
                                    "No Alchitry boards found".to_owned()
                                } else {
                                    format!("{} serial device(s) found", devices.len())
                                };
                            }
                            panel.devices = devices;
                        }
                        Err(error) => {
                            if panel.connection.is_none() && panel.paused_for_load.is_none() {
                                panel.status = format!("Device scan failed: {error}");
                            }
                        }
                    }
                    cx.notify();
                    panel.notify_tab_group(cx);
                });
            })
            .detach();
        }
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

        self.paused_for_load = None;
        self.establish_connection(board, index, baud, "Connected", cx);
    }

    fn establish_connection(
        &mut self,
        board: Board,
        index: usize,
        baud: u32,
        connected_status: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(previous) = self.connection.take() {
            previous.stop.store(true, Ordering::Relaxed);
        }
        self.next_connection_id = self.next_connection_id.wrapping_add(1);
        let connection_id = self.next_connection_id;
        let stop = Arc::new(AtomicBool::new(false));

        #[cfg(test)]
        if let Some(hook) = self.test_connect_hook.clone() {
            match (hook.borrow_mut())(board, index, baud) {
                Ok((writer, receiver)) => {
                    self.connection = Some(SerialConnection {
                        id: connection_id,
                        board,
                        index,
                        baud,
                        stop,
                        tx: writer,
                    });
                    self.status = connected_status.to_owned();
                    self.listen_for_serial_events(connection_id, receiver, cx);
                }
                Err(error) => {
                    self.status = if connected_status == "Reconnected" {
                        format!("Reconnect failed: {error}")
                    } else {
                        format!("Serial connection failed: {error}")
                    };
                }
            }
            self.notify_tab_group(cx);
            cx.notify();
            return;
        }

        let thread_stop = stop.clone();
        let (writer, writes) = async_channel::unbounded();
        let (events, receiver) = async_channel::unbounded();
        thread::spawn(move || serial_worker(board, index, baud, thread_stop, writes, events));
        self.connection = Some(SerialConnection {
            id: connection_id,
            board,
            index,
            baud,
            stop,
            tx: writer,
        });
        self.status = connected_status.to_owned();
        self.listen_for_serial_events(connection_id, receiver, cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.paused_for_load = None;
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
        self.status = "Disconnected".to_owned();
        self.notify_tab_group(cx);
        cx.notify();
    }

    pub(crate) fn pause_for_load(&mut self, cx: &mut Context<Self>) {
        if !self.auto_reconnect_on_load {
            return;
        }
        let Some(connection) = self.connection.take() else {
            return;
        };
        connection.stop.store(true, Ordering::Relaxed);
        self.paused_for_load = Some((connection.board, connection.index, connection.baud));
        self.status = "Paused during FPGA load…".to_owned();
        self.notify_tab_group(cx);
        cx.notify();
    }

    pub(crate) fn resume_after_load(&mut self, cx: &mut Context<Self>) {
        let Some((board, index, baud)) = self.paused_for_load.take() else {
            return;
        };
        if !self.auto_reconnect_on_load || self.connection.is_some() {
            return;
        }

        #[cfg(test)]
        if self.test_connect_hook.is_some() {
            self.establish_connection(board, index, baud, "Reconnected", cx);
        }

        #[cfg(not(test))]
        {
            self.status = "Reconnecting…".to_owned();
            self.notify_tab_group(cx);
            cx.notify();

            let panel = cx.entity().downgrade();
            let (sender, receiver) = async_channel::bounded(1);
            thread::spawn(move || {
                // Brief settle time after FPGA programming before reopening the FTDI UART channel.
                thread::sleep(Duration::from_millis(150));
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
                    if panel.connection.is_some()
                        || !panel.auto_reconnect_on_load
                        || panel.paused_for_load.is_some()
                    {
                        return;
                    }
                    match result {
                        Ok(found) => {
                            let devices = collect_detected_devices(found);
                            let target = (board, index);
                            panel.devices = devices.clone();
                            if devices.contains(&target) {
                                panel.selected_device = Some(target);
                                panel.establish_connection(board, index, baud, "Reconnected", cx);
                            } else {
                                panel.selected_device = devices.first().copied();
                                panel.status = format!(
                                    "Reconnect failed: {} · {} is no longer available",
                                    board.name(),
                                    index + 1
                                );
                                panel.notify_tab_group(cx);
                                cx.notify();
                            }
                        }
                        Err(error) => {
                            panel.status = format!("Reconnect failed: {error}");
                            panel.notify_tab_group(cx);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn listen_for_serial_events(
        &self,
        connection_id: u64,
        receiver: async_channel::Receiver<SerialEvent>,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(event) = receiver.recv().await {
                let closed = matches!(event, SerialEvent::Closed | SerialEvent::Error(_));
                let mut active = false;
                let result = panel.update(cx, |panel, cx| {
                    if !panel
                        .connection
                        .as_ref()
                        .is_some_and(|connection| connection.id == connection_id)
                    {
                        return;
                    }
                    active = true;
                    match event {
                        SerialEvent::Data(bytes) => panel.feed_bytes(&bytes),
                        SerialEvent::Closed => {
                            panel.connection = None;
                            panel.status = "Disconnected".to_owned();
                            panel.notify_tab_group(cx);
                        }
                        SerialEvent::Error(error) => {
                            if let Some(connection) = panel.connection.take() {
                                connection.stop.store(true, Ordering::Relaxed);
                            }
                            panel.status = format!("Serial connection failed: {error}");
                            panel.notify_tab_group(cx);
                        }
                    }
                    cx.notify();
                });
                if result.is_err() || !active || closed {
                    break;
                }
            }
        })
        .detach();
    }

    fn feed_bytes(&mut self, bytes: &[u8]) {
        self.needs_sync = true;
        self.log_buffer.push_rx(bytes, Timestamp::now());
    }

    fn send_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) -> bool {
        let Some(connection) = &self.connection else {
            return false;
        };
        if bytes.is_empty() {
            return true;
        }
        if self.local_echo {
            self.log_buffer.push_tx(&bytes, Timestamp::now());
            self.needs_sync = true;
        }
        let _ = connection.tx.try_send(bytes);
        cx.notify();
        true
    }

    fn set_display_mode(&mut self, mode: DisplayMode, cx: &mut Context<Self>) {
        if self.display_mode != mode {
            self.display_mode = mode;
            self.needs_sync = true;
            cx.notify();
        }
    }

    fn toggle_timestamps(&mut self, cx: &mut Context<Self>) {
        self.show_timestamps = !self.show_timestamps;
        self.needs_sync = true;
        cx.notify();
    }

    fn toggle_local_echo(&mut self, cx: &mut Context<Self>) {
        self.local_echo = !self.local_echo;
        cx.notify();
    }

    pub(crate) fn set_auto_scroll(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.auto_scroll = enabled;
        if enabled {
            self.editor.update(cx, |state, cx| {
                state.set_scroll_y_f64(-1_000_000_000.0, cx);
            });
        }
        cx.notify();
    }

    fn toggle_auto_scroll(&mut self, cx: &mut Context<Self>) {
        self.set_auto_scroll(!self.auto_scroll, cx);
    }

    fn toggle_auto_reconnect(&mut self, cx: &mut Context<Self>) {
        self.auto_reconnect_on_load = !self.auto_reconnect_on_load;
        if !self.auto_reconnect_on_load && self.paused_for_load.take().is_some() {
            self.status = "Disconnected".to_owned();
        }
        cx.notify();
    }

    fn clear_terminal(&mut self, cx: &mut Context<Self>) {
        self.log_buffer.clear();
        self.needs_sync = true;
        cx.notify();
    }

    pub(crate) fn export_log_to(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let (content, _) = self
            .log_buffer
            .format(self.display_mode, self.show_timestamps);
        match export_log_to_path(path, &content) {
            Ok(()) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("serial-log.txt");
                self.status = format!("Exported log to {name}");
                cx.notify();
                Ok(())
            }
            Err(error) => {
                let message = format!("Export failed: {error}");
                self.status = message.clone();
                cx.notify();
                Err(message)
            }
        }
    }

    fn export_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(test)]
        if let Some(path) = self.test_export_path.clone() {
            let _ = self.export_log_to(&path, cx);
            return;
        }

        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let path = rfd::AsyncFileDialog::new()
                .set_title("Export Serial Terminal Log")
                .set_file_name("serial-log.txt")
                .add_filter("Log / Text Files", &["txt", "log"])
                .save_file()
                .await
                .map(|file| file.path().to_path_buf());
            let Some(path) = path else {
                return;
            };
            let _ = panel.update(cx, |panel, cx| {
                let _ = panel.export_log_to(&path, cx);
            });
        })
        .detach();
    }

    fn on_terminal_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta_y = event.delta.pixel_delta(px(20.0)).y;
        if delta_y > px(0.0) && self.auto_scroll {
            self.auto_scroll = false;
            cx.notify();
        }
    }

    fn synchronize_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.needs_sync {
            return;
        }
        self.needs_sync = false;
        let (updated_text, raw_cursor) = self
            .log_buffer
            .format(self.display_mode, self.show_timestamps);
        let current_text = self.editor.read(cx).value().to_string();
        let cursor = raw_cursor.min(updated_text.len());
        let mut auto_scroll = self.auto_scroll;
        if current_text != updated_text
            && let Some((range, replacement)) = minimal_text_edit(&current_text, &updated_text)
        {
            self.editor.update(cx, |state, cx| {
                let prev_scroll_y = state.scroll_y_f64();
                let viewport_height = f64::from(f32::from(state.input_bounds().size.height));
                let content_height = state.content_height_f64();
                if auto_scroll
                    && is_scrolled_above_bottom(viewport_height, content_height, prev_scroll_y)
                {
                    auto_scroll = false;
                }
                let had_selection = state
                    .selections()
                    .iter()
                    .any(|(selection, _)| !selection.is_empty());
                state.set_readonly(false, cx);
                let rope = state.text();
                let range_utf16 = rope.offset_to_offset_utf16(range.start)
                    ..rope.offset_to_offset_utf16(range.end);
                state.replace_text_in_range(Some(range_utf16), &replacement, window, cx);
                state.set_readonly(true, cx);
                if auto_scroll {
                    if !had_selection {
                        state.set_selected_range(cursor..cursor, cx);
                    }
                    state.set_scroll_y_f64(-1_000_000_000.0, cx);
                } else {
                    state.set_scroll_y_f64(prev_scroll_y, cx);
                }
            });
        } else {
            self.editor.update(cx, |state, cx| {
                let prev_scroll_y = state.scroll_y_f64();
                let viewport_height = f64::from(f32::from(state.input_bounds().size.height));
                let content_height = state.content_height_f64();
                if auto_scroll
                    && is_scrolled_above_bottom(viewport_height, content_height, prev_scroll_y)
                {
                    auto_scroll = false;
                }
                let had_selection = state
                    .selections()
                    .iter()
                    .any(|(selection, _)| !selection.is_empty());
                if auto_scroll {
                    if !had_selection {
                        state.set_selected_range(cursor..cursor, cx);
                    }
                    state.set_scroll_y_f64(-1_000_000_000.0, cx);
                } else {
                    state.set_scroll_y_f64(prev_scroll_y, cx);
                }
            });
        }
        self.auto_scroll = auto_scroll;
    }

    fn capture_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.connection.is_none() {
            return;
        }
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
            self.send_bytes(bytes, cx);
            cx.stop_propagation();
        }
    }

    fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }
}

#[cfg(not(test))]
fn collect_detected_devices(
    found: std::collections::HashMap<Option<Board>, usize>,
) -> Vec<(Board, usize)> {
    let mut devices = found
        .into_iter()
        .filter_map(|(board, count)| board.map(|board| (board, count)))
        .flat_map(|(board, count)| (0..count).map(move |index| (board, index)))
        .collect::<Vec<_>>();
    devices.sort_by_key(|(board, index)| (board.name(), *index));
    devices
}

fn mode_button(id: &'static str, mode: DisplayMode, active: bool) -> Button {
    Button::new(id)
        .small()
        .label(mode.label())
        .selected(active)
        .toggled(active)
        .when(active, |button| button.primary())
        .when(!active, |button| button.outline())
}

fn toggle_pill_button(
    id: &'static str,
    label: &'static str,
    tooltip: &'static str,
    active: bool,
) -> Button {
    Button::new(id)
        .small()
        .label(label)
        .selected(active)
        .toggled(active)
        .tooltip(tooltip)
        .when(active, |button| button.primary())
        .when(!active, |button| button.outline())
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
        let display_mode = self.display_mode;
        let show_timestamps = self.show_timestamps;
        let local_echo = self.local_echo;
        let auto_scroll = self.auto_scroll;
        let auto_reconnect_on_load = self.auto_reconnect_on_load;
        let theme = cx.theme();
        let border_color = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono_font = theme.mono_font_family.clone();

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
            .key_context(SERIAL_TERMINAL_CONTEXT)
            .on_action(cx.listener(|panel, _: &ClearSerialTerminal, _, cx| {
                panel.clear_terminal(cx);
            }))
            .on_action(cx.listener(|panel, _: &Search, window, cx| {
                panel
                    .search_bar
                    .update(cx, |bar, cx| bar.open(false, window, cx));
            }))
            .on_action(cx.listener(|panel, _: &Replace, window, cx| {
                panel
                    .search_bar
                    .update(cx, |bar, cx| bar.open(true, window, cx));
            }))
            .on_action(cx.listener(|panel, _: &Escape, window, cx| {
                let closed = panel
                    .search_bar
                    .update(cx, |bar, cx| bar.close(true, window, cx));
                if !closed {
                    cx.propagate();
                }
            }))
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .border_b_1()
                    .border_color(border_color)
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
                            .w(px(116.))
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
                        toggle_pill_button(
                            "serial-auto-reconnect-toggle",
                            "Reconnect on load",
                            "Automatically pause serial connection during FPGA load and reconnect afterward",
                            auto_reconnect_on_load,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_auto_reconnect(cx))),
                    )
                    .child(
                        div()
                            .id("serial-terminal-status")
                            .test_support()
                            .flex_1()
                            .min_w(px(120.))
                            .text_sm()
                            .text_color(muted_fg)
                            .child(status),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .border_b_1()
                    .border_color(border_color)
                    .child(
                        mode_button(
                            "serial-mode-ascii",
                            DisplayMode::Ascii,
                            display_mode == DisplayMode::Ascii,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.set_display_mode(DisplayMode::Ascii, cx);
                        })),
                    )
                    .child(
                        mode_button(
                            "serial-mode-hex",
                            DisplayMode::Hex,
                            display_mode == DisplayMode::Hex,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.set_display_mode(DisplayMode::Hex, cx);
                        })),
                    )
                    .child(
                        mode_button(
                            "serial-mode-hex-ascii",
                            DisplayMode::HexAscii,
                            display_mode == DisplayMode::HexAscii,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| {
                            panel.set_display_mode(DisplayMode::HexAscii, cx);
                        })),
                    )
                    .child(div().w(px(1.)).h(px(16.)).mx_1().bg(border_color))
                    .child(
                        toggle_pill_button(
                            "serial-timestamps-toggle",
                            "Timestamps",
                            "Prefix each line/packet with [HH:MM:SS.mmm] in local time",
                            show_timestamps,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_timestamps(cx))),
                    )
                    .child(
                        toggle_pill_button(
                            "serial-local-echo-toggle",
                            "Local Echo",
                            "Echo transmitted bytes into the terminal buffer",
                            local_echo,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_local_echo(cx))),
                    )
                    .child(
                        toggle_pill_button(
                            "serial-autoscroll-toggle",
                            "Auto-Scroll",
                            if auto_scroll {
                                "Automatically scroll to bottom as new output arrives (click to disable)"
                            } else {
                                "Enable automatic scrolling and jump to bottom"
                            },
                            auto_scroll,
                        )
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_auto_scroll(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("serial-clear-button")
                            .small()
                            .outline()
                            .label("Clear")
                            .tooltip("Clear terminal buffer")
                            .on_click(cx.listener(|panel, _, _, cx| panel.clear_terminal(cx))),
                    )
                    .child(
                        Button::new("serial-export-button")
                            .small()
                            .outline()
                            .label("Export Log…")
                            .tooltip("Save current terminal output to a file")
                            .on_click(
                                cx.listener(|panel, _, window, cx| panel.export_log(window, cx)),
                            ),
                    ),
            )
            .child(self.search_bar.clone())
            .child(
                div()
                    .id("serial-terminal-text")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .font_family(mono_font)
                    .capture_key_down(cx.listener(Self::capture_key_down))
                    .on_scroll(cx.listener(Self::on_terminal_scroll))
                    .child(editor),
            )
    }
}
