//! Reusable board detection state and connection toolbar controls shared across
//! the Serial Terminal, Register Interface, and Hardware Debugger panels.

use std::{collections::HashMap, rc::Rc};
#[cfg(not(test))]
use std::{thread, time::Duration};

use alchitry_boards::Board;
#[cfg(not(test))]
use alchitry_interface::UsbUtil;
use gpui_kit::{
    base::Disableable as _,
    component::{Icon, Sizable as _, input::InputState, menu::PopupMenuItem},
    prelude::FluentBuilder as _,
    *,
};

use crate::ui::{LabsButtonExt, LabsDropdownMenu, dropdown_button, text_input, toggle_icon_button};

/// Shared state for tracking detected Alchitry boards and the active selection.
#[derive(Clone, Debug, Default)]
pub(crate) struct BoardConnectionState {
    devices: Vec<(Board, usize)>,
    selected_device: Option<(Board, usize)>,
    refresh_generation: u64,
}

impl BoardConnectionState {
    #[cfg(test)]
    pub(crate) fn devices(&self) -> &[(Board, usize)] {
        &self.devices
    }

    pub(crate) fn selected(&self) -> Option<(Board, usize)> {
        self.selected_device
    }

    pub(crate) fn select(&mut self, device: Option<(Board, usize)>) {
        self.selected_device = device;
    }

    #[cfg(test)]
    pub(crate) fn set_selected_for_test(&mut self, device: Option<(Board, usize)>) {
        self.selected_device = device;
        if let Some(device) = device
            && !self.devices.contains(&device)
        {
            self.devices.push(device);
        }
    }

    #[cfg(test)]
    pub(crate) fn clear(&mut self) {
        self.devices.clear();
        self.selected_device = None;
    }

    #[cfg(test)]
    pub(crate) fn selected_label(&self) -> String {
        match self.selected_device {
            Some((board, index)) => format_board_device(board, index),
            None => "No board".to_owned(),
        }
    }

    pub(crate) fn apply_devices(&mut self, devices: Vec<(Board, usize)>) -> usize {
        self.selected_device = self
            .selected_device
            .filter(|device| devices.contains(device))
            .or_else(|| devices.first().copied());
        let count = devices.len();
        self.devices = devices;
        count
    }

    #[cfg(test)]
    pub(crate) fn apply_scan_result(&mut self, found: HashMap<Option<Board>, usize>) -> usize {
        self.apply_devices(collect_detected_devices(found))
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn next_refresh_generation(&mut self) -> u64 {
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        self.refresh_generation
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn is_current_generation(&self, generation: u64) -> bool {
        self.refresh_generation == generation
    }
}

/// Formats a detected board and zero-based device index for menus and labels.
pub(crate) fn format_board_device(board: Board, index: usize) -> String {
    format!("{} · {}", board.name(), index + 1)
}

/// Flattens and deterministically sorts the map returned by `UsbUtil::try_detect_attached_boards`.
pub(crate) fn collect_detected_devices(
    found: HashMap<Option<Board>, usize>,
) -> Vec<(Board, usize)> {
    let mut devices = found
        .into_iter()
        .filter_map(|(board, count)| board.map(|board| (board, count)))
        .flat_map(|(board, count)| (0..count).map(move |index| (board, index)))
        .collect::<Vec<_>>();
    devices.sort_by_key(|(board, index)| (board.name(), *index));
    devices
}

/// Runs a non-blocking USB board scan off the UI thread (with optional settle
/// delay after FPGA programming) and delivers the detected board list back to
/// the caller entity.
#[cfg(not(test))]
pub(crate) fn spawn_board_scan<V: 'static>(
    delay: Option<Duration>,
    cx: &mut Context<V>,
    on_result: impl FnOnce(&mut V, Result<Vec<(Board, usize)>, String>, &mut Context<V>) + 'static,
) {
    let entity = cx.entity().downgrade();
    let (sender, receiver) = async_channel::bounded(1);
    thread::spawn(move || {
        if let Some(delay) = delay {
            thread::sleep(delay);
        }
        let _lock = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let result = UsbUtil::try_detect_attached_boards()
            .map(collect_detected_devices)
            .map_err(|error| error.to_string());
        let _ = sender.send_blocking(result);
    });
    cx.spawn(async move |_, cx| {
        let Ok(result) = receiver.recv().await else {
            return;
        };
        let _ = entity.update(cx, |view, cx| {
            on_result(view, result, cx);
        });
    })
    .detach();
}

type SelectHandler<V> = Rc<dyn Fn(&mut V, (Board, usize), &mut Window, &mut Context<V>)>;
type ActionHandler<V> = Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>;

/// Width of the baud rate input field inside [`SerialBoardConnectionControls`].
const BAUD_INPUT_WIDTH: Pixels = px(108.);

/// Reusable board picker dropdown, icon-only Connect/Disconnect toggle button,
/// and icon-only Reconnect-on-load toggle button with a single consistent UI
/// across all panels.
pub(crate) struct BoardConnectionControls<V: 'static> {
    entity: Entity<V>,
    device_selector_id: ElementId,
    connect_button_id: ElementId,
    reconnect_button_id: ElementId,
    devices: Vec<(Board, usize)>,
    selected: Option<(Board, usize)>,
    connected: bool,
    auto_reconnect_on_load: bool,
    on_select: SelectHandler<V>,
    on_refresh: ActionHandler<V>,
    on_connect: ActionHandler<V>,
    on_disconnect: ActionHandler<V>,
    on_toggle_reconnect: ActionHandler<V>,
}

impl<V: 'static> BoardConnectionControls<V> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        entity: Entity<V>,
        device_selector_id: impl Into<ElementId>,
        connect_button_id: impl Into<ElementId>,
        reconnect_button_id: impl Into<ElementId>,
        state: &BoardConnectionState,
        connected: bool,
        auto_reconnect_on_load: bool,
        on_select: impl Fn(&mut V, (Board, usize), &mut Window, &mut Context<V>) + 'static,
        on_refresh: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        on_connect: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        on_disconnect: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
        on_toggle_reconnect: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        Self {
            entity,
            device_selector_id: device_selector_id.into(),
            connect_button_id: connect_button_id.into(),
            reconnect_button_id: reconnect_button_id.into(),
            devices: state.devices.clone(),
            selected: state.selected_device,
            connected,
            auto_reconnect_on_load,
            on_select: Rc::new(on_select),
            on_refresh: Rc::new(on_refresh),
            on_connect: Rc::new(on_connect),
            on_disconnect: Rc::new(on_disconnect),
            on_toggle_reconnect: Rc::new(on_toggle_reconnect),
        }
    }

    pub(crate) fn render(self, cx: &mut Context<V>) -> AnyElement {
        let connected = self.connected;
        let selected = self.selected;
        let devices = self.devices;
        let device_label = match selected {
            Some((board, index)) => format_board_device(board, index),
            None => "No board".to_owned(),
        };

        let entity_for_menu = self.entity.clone();
        let on_select = self.on_select;
        let on_refresh = self.on_refresh;
        let device_button = dropdown_button(self.device_selector_id, device_label, cx)
            .small()
            .flex_shrink_0()
            .disabled_flat(connected)
            .dropdown_menu(move |mut menu, window, _cx| {
                if devices.is_empty() {
                    menu = menu.item(PopupMenuItem::new("No Alchitry boards found").disabled(true));
                } else {
                    for &device in &devices {
                        let view = entity_for_menu.clone();
                        let on_select = on_select.clone();
                        let label = format_board_device(device.0, device.1);
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(selected == Some(device))
                                .on_click(window.listener_for(
                                    &view,
                                    move |panel, _, window, cx| {
                                        on_select(panel, device, window, cx);
                                    },
                                )),
                        );
                    }
                }
                let view = entity_for_menu.clone();
                let on_refresh = on_refresh.clone();
                menu.separator()
                    .item(PopupMenuItem::new("Refresh").on_click(window.listener_for(
                        &view,
                        move |panel, _, window, cx| {
                            on_refresh(panel, window, cx);
                        },
                    )))
            });

        let on_connect = self.on_connect;
        let on_disconnect = self.on_disconnect;
        let connect_disabled = !connected && selected.is_none();
        let connect_tooltip = if connected { "Disconnect" } else { "Connect" };

        let connect_button = toggle_icon_button(
            self.connect_button_id,
            Icon::default().path(if connected {
                "alchitry/icons/link-off.svg"
            } else {
                "alchitry/icons/link.svg"
            }),
            connect_tooltip,
            connected,
            cx,
        )
        .disabled_flat(connect_disabled)
        .when(connected, |btn| {
            btn.on_click(cx.listener(move |panel, _, window, cx| {
                on_disconnect(panel, window, cx);
            }))
        })
        .when(!connected, |btn| {
            btn.on_click(cx.listener(move |panel, _, window, cx| {
                on_connect(panel, window, cx);
            }))
        });

        let on_toggle_reconnect = self.on_toggle_reconnect;
        let reconnect_button = toggle_icon_button(
            self.reconnect_button_id,
            Icon::default().path("alchitry/icons/reconnect.svg"),
            "Reconnect on load",
            self.auto_reconnect_on_load,
            cx,
        )
        .on_click(cx.listener(move |panel, _, window, cx| {
            on_toggle_reconnect(panel, window, cx);
        }));

        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .child(device_button)
            .child(connect_button)
            .child(reconnect_button)
            .into_any_element()
    }
}

/// Composes [`BoardConnectionControls`] with a baud rate input for UART-backed
/// panels (Serial Terminal, Register Interface, and UART-mode Hardware Debugger).
pub(crate) struct SerialBoardConnectionControls<V: 'static> {
    connection: BoardConnectionControls<V>,
    baud_input: Entity<InputState>,
}

impl<V: 'static> SerialBoardConnectionControls<V> {
    pub(crate) fn new(
        connection: BoardConnectionControls<V>,
        baud_input: Entity<InputState>,
    ) -> Self {
        Self {
            connection,
            baud_input,
        }
    }

    pub(crate) fn render(self, cx: &mut Context<V>) -> AnyElement {
        let connected = self.connection.connected;
        let baud_input = div()
            .w(BAUD_INPUT_WIDTH)
            .flex_shrink_0()
            .child(text_input(&self.baud_input).small().disabled(connected));

        div()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .child(self.connection.render(cx))
            .child(baud_input)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use alchitry_boards::Board;

    use super::BoardConnectionState;

    #[test]
    fn board_connection_state_sorts_preserves_and_falls_back_selection() {
        let mut state = BoardConnectionState::default();
        assert_eq!(state.selected_label(), "No board");

        let mut found = HashMap::new();
        found.insert(Some(Board::Cu), 1);
        found.insert(Some(Board::Au), 2);
        found.insert(None, 3);
        let count = state.apply_scan_result(found);
        assert_eq!(count, 3);
        assert_eq!(
            state.devices(),
            &[(Board::Au, 0), (Board::Au, 1), (Board::Cu, 0)]
        );
        assert_eq!(state.selected(), Some((Board::Au, 0)));
        assert_eq!(state.selected_label(), "Alchitry Au · 1");

        // Manual selection persists across rescans while device remains attached.
        state.select(Some((Board::Cu, 0)));
        let mut found2 = HashMap::new();
        found2.insert(Some(Board::Au), 1);
        found2.insert(Some(Board::Cu), 1);
        state.apply_scan_result(found2);
        assert_eq!(state.selected(), Some((Board::Cu, 0)));

        // When selected board disconnects, selection falls back to first attached board.
        let mut found3 = HashMap::new();
        found3.insert(Some(Board::Au), 1);
        state.apply_scan_result(found3);
        assert_eq!(state.selected(), Some((Board::Au, 0)));

        // Refresh generation tracks stale async scans.
        let g1 = state.next_refresh_generation();
        let g2 = state.next_refresh_generation();
        assert!(!state.is_current_generation(g1));
        assert!(state.is_current_generation(g2));

        state.clear();
        assert!(state.devices().is_empty());
        assert_eq!(state.selected(), None);
    }
}
