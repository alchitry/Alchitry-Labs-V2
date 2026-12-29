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
use gpui_kit::{
    base::{
        TestSupportExt,
        input::{Escape, Replace, Search},
    },
    component::{
        ActiveTheme, Icon, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Editor, EditorState, GutterStyle, InputState, RopeExt, default_context_menu},
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    panels::editor::minimal_text_edit,
    services::board_connections::{BoardConnections, BoardSnapshot},
    ui::{
        BoardConnectionControls, BoardConnectionState, EditorSearchBar, MultiSliderOption,
        SerialBoardConnectionControls, SmoothEditorScroll, SmoothScrollEditor,
        fading_tab_close_button, multi_slider, secondary_button, tab_close_button, toggle_button,
    },
    workspace::WorkspaceShell,
};

#[cfg(test)]
pub(crate) use buffer::{DisplayMode, Timestamp};
#[cfg(not(test))]
use buffer::{DisplayMode, Timestamp};
use buffer::{SerialLogBuffer, is_scrolled_above_bottom};
pub(crate) use buffer::{TerminalBuffer, feed_utf8_bytes};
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
    smooth_scroll: SmoothEditorScroll,
    panel_focus_handle: FocusHandle,
    search_bar: Entity<EditorSearchBar>,
    pub(crate) baud_input: Entity<InputState>,
    shell: WeakEntity<WorkspaceShell>,
    board_connections: Entity<BoardConnections>,
    _board_connections_subscription: Subscription,
    board_connection: BoardConnectionState,
    connection: Option<SerialConnection>,
    next_connection_id: u64,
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

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if active {
            WorkspaceShell::notify_non_editor_panel_activated(
                self.shell.clone(),
                cx.entity_id(),
                window,
                cx,
            );
        }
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
        let smooth_scroll = SmoothEditorScroll::new(&editor);
        let search_bar = EditorSearchBar::new(&editor, window, cx);
        let baud_input = cx.new(|cx| InputState::new(window, cx).placeholder("Baud rate"));
        baud_input.update(cx, |input, cx| {
            input.set_value(DEFAULT_BAUD_RATE.to_string(), window, cx);
        });
        let board_connections = BoardConnections::global(cx);
        let board_connections_sub = cx.observe(&board_connections, |panel, connections, cx| {
            let snapshot = connections.read(cx).snapshot().clone();
            panel.sync_connected_boards(&snapshot, cx);
        });
        let initial_snapshot = board_connections.read(cx).snapshot().clone();
        let mut panel = Self {
            editor,
            smooth_scroll,
            panel_focus_handle: cx.focus_handle(),
            search_bar,
            baud_input,
            shell,
            board_connections,
            _board_connections_subscription: board_connections_sub,
            board_connection: BoardConnectionState::default(),
            connection: None,
            next_connection_id: 0,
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
        panel.sync_connected_boards(&initial_snapshot, cx);
        panel
    }

    pub(crate) fn panel_focus_handle(&self) -> FocusHandle {
        self.panel_focus_handle.clone()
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
        self.board_connection.set_selected_for_test(device);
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

    fn sync_connected_boards(&mut self, snapshot: &BoardSnapshot, cx: &mut Context<Self>) {
        let count = self.board_connection.apply_snapshot(snapshot);
        if self.connection.is_none() && self.paused_for_load.is_none() {
            if let Some(error) = &snapshot.last_error {
                self.status = format!("Device scan failed: {error}");
            } else if snapshot.scanned || cfg!(test) {
                self.status = if count == 0 {
                    "No Alchitry boards found".to_owned()
                } else {
                    format!("{count} serial device(s) found")
                };
            }
        }
        cx.notify();
        self.notify_tab_group(cx);
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some((board, index)) = self.board_connection.selected() else {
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

        let connections = self.board_connections.read(cx).handle();
        let thread_stop = stop.clone();
        let (writer, writes) = async_channel::unbounded();
        let (events, receiver) = async_channel::unbounded();
        thread::spawn(move || {
            serial_worker(connections, board, index, baud, thread_stop, writes, events)
        });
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

            let connections = self.board_connections.read(cx).handle();
            cx.spawn(async move |panel, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let snapshot = cx
                    .background_executor()
                    .spawn(
                        async move { connections.refresh_and_snapshot(Duration::from_millis(600)) },
                    )
                    .await;
                let _ = panel.update(cx, |panel, cx| {
                    if panel.connection.is_some()
                        || !panel.auto_reconnect_on_load
                        || panel.paused_for_load.is_some()
                    {
                        return;
                    }
                    if let Some(error) = &snapshot.last_error {
                        panel.status = format!("Reconnect failed: {error}");
                        panel.notify_tab_group(cx);
                        cx.notify();
                        return;
                    }
                    let target = (board, index);
                    let target_present = snapshot.has_board_at(board, index);
                    panel.board_connection.apply_snapshot(&snapshot);
                    if target_present {
                        panel.board_connection.select(Some(target));
                        panel.establish_connection(board, index, baud, "Reconnected", cx);
                    } else {
                        panel.status = format!(
                            "Reconnect failed: {} · {} is no longer available",
                            board.name(),
                            index + 1
                        );
                        panel.notify_tab_group(cx);
                        cx.notify();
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
            self.smooth_scroll.stop();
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
        let mut tailing_to_bottom = false;
        let smooth_scroll = &self.smooth_scroll;
        if current_text != updated_text
            && let Some((range, replacement)) = minimal_text_edit(&current_text, &updated_text)
        {
            self.editor.update(cx, |state, cx| {
                let prev_scroll = state.scroll_offset();
                let prev_scroll_y = state.scroll_y_f64();
                let effective = smooth_scroll
                    .effective_offset(point(f64::from(f32::from(prev_scroll.x)), prev_scroll_y));
                let viewport_height = f64::from(f32::from(state.input_bounds().size.height));
                let content_height = state.content_height_f64();
                if auto_scroll
                    && is_scrolled_above_bottom(viewport_height, content_height, effective.y)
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
                    tailing_to_bottom = true;
                } else {
                    state.set_scroll_y_f64(effective.y, cx);
                }
            });
        } else {
            self.editor.update(cx, |state, cx| {
                let prev_scroll = state.scroll_offset();
                let prev_scroll_y = state.scroll_y_f64();
                let effective = smooth_scroll
                    .effective_offset(point(f64::from(f32::from(prev_scroll.x)), prev_scroll_y));
                let viewport_height = f64::from(f32::from(state.input_bounds().size.height));
                let content_height = state.content_height_f64();
                if auto_scroll
                    && is_scrolled_above_bottom(viewport_height, content_height, effective.y)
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
                    tailing_to_bottom = true;
                } else {
                    state.set_scroll_y_f64(effective.y, cx);
                }
            });
        }
        if tailing_to_bottom {
            self.smooth_scroll.stop();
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
        let editor_state = self.editor.clone();
        let connected = self.connection.is_some();
        let status = self.status.clone();
        let display_mode = self.display_mode;
        let show_timestamps = self.show_timestamps;
        let local_echo = self.local_echo;
        let auto_scroll = self.auto_scroll;
        let auto_reconnect_on_load = self.auto_reconnect_on_load;
        let connection_controls = SerialBoardConnectionControls::new(
            BoardConnectionControls::new(
                cx.entity(),
                "serial-device-selector",
                "serial-connect-toggle",
                "serial-auto-reconnect-toggle",
                &self.board_connection,
                connected,
                auto_reconnect_on_load,
                |panel, device, _, cx| {
                    panel.board_connection.select(Some(device));
                    cx.notify();
                },
                |panel, _, cx| panel.connect(cx),
                |panel, _, cx| panel.disconnect(cx),
                |panel, _, cx| panel.toggle_auto_reconnect(cx),
            ),
            self.baud_input.clone(),
        )
        .render(cx);
        let theme = cx.theme();
        let border_color = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono_font = theme.mono_font_family.clone();

        let panel_for_scroll = cx.weak_entity();
        let editor = SmoothScrollEditor::new(
            "smooth-scroll-serial-terminal",
            &self.smooth_scroll,
            Editor::new(&self.editor)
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
                }),
        )
        .on_wheel(move |event, window, cx| {
            let _ = panel_for_scroll.update(cx, |panel, cx| {
                panel.on_terminal_scroll(event, window, cx);
            });
        });

        div()
            .id("serial-terminal-panel")
            .track_focus(&self.panel_focus_handle)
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
                    .child(connection_controls)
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
                    .child({
                        let panel = cx.weak_entity();
                        multi_slider(
                            "serial-mode-slider",
                            vec![
                                MultiSliderOption::new(
                                    DisplayMode::Ascii,
                                    DisplayMode::Ascii.label(),
                                    "serial-mode-ascii",
                                ),
                                MultiSliderOption::new(
                                    DisplayMode::Hex,
                                    DisplayMode::Hex.label(),
                                    "serial-mode-hex",
                                ),
                                MultiSliderOption::new(
                                    DisplayMode::HexAscii,
                                    DisplayMode::HexAscii.label(),
                                    "serial-mode-hex-ascii",
                                ),
                            ],
                            display_mode,
                            window,
                            cx,
                            move |mode, _window, cx| {
                                let _ = panel
                                    .update(cx, |panel, cx| panel.set_display_mode(mode, cx));
                            },
                        )
                    })
                    .child(div().w(px(1.)).h(px(16.)).mx_1().bg(border_color))
                    .child(
                        toggle_button(
                            "serial-timestamps-toggle",
                            "Timestamps",
                            show_timestamps,
                            cx,
                        )
                        .small()
                        .tooltip("Prefix each line/packet with [HH:MM:SS.mmm] in local time")
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_timestamps(cx))),
                    )
                    .child(
                        toggle_button(
                            "serial-local-echo-toggle",
                            "Local Echo",
                            local_echo,
                            cx,
                        )
                        .small()
                        .tooltip("Echo transmitted bytes into the terminal buffer")
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_local_echo(cx))),
                    )
                    .child(
                        toggle_button(
                            "serial-autoscroll-toggle",
                            "Auto-Scroll",
                            auto_scroll,
                            cx,
                        )
                        .small()
                        .tooltip(if auto_scroll {
                            "Automatically scroll to bottom as new output arrives (click to disable)"
                        } else {
                            "Enable automatic scrolling and jump to bottom"
                        })
                        .on_click(cx.listener(|panel, _, _, cx| panel.toggle_auto_scroll(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        secondary_button("serial-clear-button", "Clear", cx)
                            .small()
                            .tooltip("Clear terminal buffer")
                            .on_click(cx.listener(|panel, _, _, cx| panel.clear_terminal(cx))),
                    )
                    .child(
                        secondary_button("serial-export-button", "Export Log…", cx)
                            .small()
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
