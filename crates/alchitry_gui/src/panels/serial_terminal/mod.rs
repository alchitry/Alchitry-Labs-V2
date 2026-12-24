mod buffer;
mod worker;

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
#[cfg(not(test))]
use alchitry_interface::UsbUtil;
use gpui_kit::{
    base::{
        Disableable,
        input::{Escape, Replace, Search},
    },
    component::{
        ActiveTheme, Icon,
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

pub(crate) use buffer::TerminalBuffer;
use buffer::feed_utf8_bytes;
use worker::{SerialEvent, serial_worker};

const DEFAULT_BAUD_RATE: u32 = 1_000_000;

pub(crate) const SERIAL_TERMINAL_CONTEXT: &str = "SerialTerminal";

actions!(alchitry_serial_terminal, [ClearSerialTerminal]);

struct SerialConnection {
    id: u64,
    stop: Arc<AtomicBool>,
    tx: async_channel::Sender<Vec<u8>>,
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
    buffer: TerminalBuffer,
    pending_bytes: Vec<u8>,
    needs_sync: bool,
    status: String,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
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
            buffer: TerminalBuffer::default(),
            pending_bytes: Vec::new(),
            needs_sync: false,
            status: "Searching for attached boards…".to_owned(),
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
        };
        panel.refresh_devices(cx);
        panel
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.devices.clear();
            self.selected_device = None;
            if self.connection.is_none() {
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
                            let mut devices = found
                                .into_iter()
                                .filter_map(|(board, count)| board.map(|board| (board, count)))
                                .flat_map(|(board, count)| {
                                    (0..count).map(move |index| (board, index))
                                })
                                .collect::<Vec<_>>();
                            devices.sort_by_key(|(board, index)| (board.name(), *index));
                            panel.selected_device = panel
                                .selected_device
                                .filter(|device| devices.contains(device))
                                .or_else(|| devices.first().copied());
                            if panel.connection.is_none() {
                                panel.status = if devices.is_empty() {
                                    "No Alchitry boards found".to_owned()
                                } else {
                                    format!("{} serial device(s) found", devices.len())
                                };
                            }
                            panel.devices = devices;
                        }
                        Err(error) => {
                            if panel.connection.is_none() {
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

        if let Some(previous) = self.connection.take() {
            previous.stop.store(true, Ordering::Relaxed);
        }
        self.next_connection_id = self.next_connection_id.wrapping_add(1);
        let connection_id = self.next_connection_id;
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (writer, writes) = async_channel::unbounded();
        let (events, receiver) = async_channel::unbounded();
        thread::spawn(move || serial_worker(board, index, baud, thread_stop, writes, events));
        self.connection = Some(SerialConnection {
            id: connection_id,
            stop,
            tx: writer,
        });
        self.status = "Connected".to_owned();
        self.listen_for_serial_events(connection_id, receiver, cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    fn disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
        self.status = "Disconnected".to_owned();
        self.notify_tab_group(cx);
        cx.notify();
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
                let rope = state.text();
                let range_utf16 = rope.offset_to_offset_utf16(range.start)
                    ..rope.offset_to_offset_utf16(range.end);
                state.replace_text_in_range(Some(range_utf16), &replacement, window, cx);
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
            .child(self.search_bar.clone())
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
