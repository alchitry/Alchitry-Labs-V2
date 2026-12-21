mod graph;
mod number;
mod protocol;
mod worker;

use std::{
    cell::{Cell, RefCell},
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
    base::{Disableable, Selectable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon,
        button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
        switch::Switch,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    ui::{
        SmoothScrollExt, SmoothScrollHandle, fading_tab_close_button, tab_close_button,
        toggle_icon_button, waveform_graph::DragPanInteraction,
    },
    workspace::WorkspaceShell,
};

pub(crate) use graph::{GraphLinkState, RealtimeGraphCanvas, RealtimeGraphData};
pub(crate) use number::{MAX_FRACTIONAL_BITS, NumberFieldState, Radix};
use worker::{RegisterCommand, RegisterEvent, register_worker};

const DEFAULT_BAUD_RATE: u32 = 1_000_000;
const GRAPH_HEIGHT_PX: f32 = 160.0;

struct RegisterConnection {
    stop: Arc<AtomicBool>,
    tx: async_channel::Sender<RegisterCommand>,
    #[cfg(test)]
    test_harness: Option<TestWorkerHarness>,
}

#[cfg(test)]
struct TestWorkerHarness {
    device: Box<dyn alchitry_interface::SerialDevice>,
    watched: Vec<u32>,
    collecting: bool,
    time_origin: std::time::Instant,
    commands: async_channel::Receiver<RegisterCommand>,
    event_tx: async_channel::Sender<RegisterEvent>,
    event_rx: async_channel::Receiver<RegisterEvent>,
}

#[derive(Clone, Debug)]
struct DragRegisterRow {
    address: u32,
}

struct DragRowPreview {
    address: u32,
    label: String,
}

impl Render for DragRowPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text = if self.label.is_empty() {
            format!("Address: {} (0x{:08X})", self.address, self.address)
        } else {
            format!("{} · 0x{:08X}", self.label, self.address)
        };
        div()
            .px_3()
            .py_1p5()
            .rounded_md()
            .border_1()
            .border_color(theme.primary)
            .bg(theme.popover.alpha(0.95))
            .text_sm()
            .text_color(theme.foreground)
            .child(text)
    }
}

pub(crate) struct RegisterRowState {
    pub(crate) address: u32,
    pub(crate) label_input: Entity<InputState>,
    pub(crate) value_input: Entity<InputState>,
    pub(crate) frac_bits_input: Entity<InputState>,
    pub(crate) value_state: NumberFieldState,
    pub(crate) frac_bits_valid: bool,
    pub(crate) running: bool,
    pub(crate) watching: bool,
    pub(crate) show_graph: bool,
    pub(crate) graph_data: Rc<RefCell<RealtimeGraphData>>,
    pub(crate) graph_interaction: Rc<RefCell<DragPanInteraction>>,
    needs_value_sync: bool,
    needs_frac_sync: bool,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct RegisterInterfacePanel {
    focus_handle: FocusHandle,
    shell: WeakEntity<WorkspaceShell>,
    baud_input: Entity<InputState>,
    address_input: Entity<InputState>,
    address_state: NumberFieldState,
    needs_address_sync: bool,
    devices: Vec<(Board, usize)>,
    selected_device: Option<(Board, usize)>,
    connection: Option<RegisterConnection>,
    pub(crate) rows: Vec<RegisterRowState>,
    pub(crate) graph_link: Rc<RefCell<GraphLinkState>>,
    pub(crate) collecting_values: bool,
    pub(crate) show_config: bool,
    pub(crate) show_labels: bool,
    status: String,
    scroll: SmoothScrollHandle,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for RegisterInterfacePanel {}

impl Focusable for RegisterInterfacePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for RegisterInterfacePanel {
    fn panel_name(&self) -> &'static str {
        "RegisterInterfacePanel"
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

impl Panel for RegisterInterfacePanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let connected = self.connection.is_some();
        let entity_id = cx.entity_id();
        let hovered = self.title_hovered.clone();
        let shell = self.shell.clone();
        let close_visible = hovered.get();
        div()
            .id("register-interface-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.5))
            .when(connected, |this| {
                this.child(
                    div()
                        .id("register-interface-link-indicator")
                        .test_support()
                        .child(
                            Icon::default()
                                .path("alchitry/icons/link.svg")
                                .size_4()
                                .text_color(theme.primary),
                        )
                        .with_animation(
                            ("register-link-pulse", entity_id),
                            Animation::new(Duration::from_millis(1800))
                                .repeat()
                                .with_easing(|t| (1.0 - (t * std::f32::consts::TAU).cos()) / 2.0),
                            |icon, t| icon.opacity(0.35 + 0.65 * t),
                        ),
                )
            })
            .child("Register Interface")
            .child(fading_tab_close_button(
                ("register-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-register-interface-tab", entity_id.as_u64()), cx)
                    .on_click(cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_register_interface(entity_id, window, cx);
                            });
                        });
                    })),
            ))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl RegisterInterfacePanel {
    pub(crate) fn new(
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let baud_input = cx.new(|cx| InputState::new(window, cx).placeholder("Baud rate"));
        baud_input.update(cx, |input, cx| {
            input.set_value(DEFAULT_BAUD_RATE.to_string(), window, cx);
        });

        let address_state = NumberFieldState::new(0, 0, false, Radix::Decimal);
        let address_input = cx.new(|cx| InputState::new(window, cx).placeholder("Address"));
        address_input.update(cx, |input, cx| {
            input.set_value(address_state.text.clone(), window, cx);
        });

        let addr_sub = cx.subscribe_in(
            &address_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let raw = input.read(cx).value().to_string();
                    if raw != this.address_state.text {
                        this.address_state.set_text(raw);
                        if input.read(cx).value().as_ref() != this.address_state.text {
                            this.needs_address_sync = true;
                        }
                        cx.notify();
                    }
                }
                InputEvent::Blur => {
                    this.address_state.reformat();
                    this.needs_address_sync = true;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.address_state.reformat();
                    this.needs_address_sync = true;
                    this.add_current_address(window, cx);
                }
                InputEvent::Focus => {}
            },
        );

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            shell,
            baud_input,
            address_input,
            address_state,
            needs_address_sync: false,
            devices: Vec::new(),
            selected_device: None,
            connection: None,
            rows: Vec::new(),
            graph_link: Rc::new(RefCell::new(GraphLinkState::default())),
            collecting_values: false,
            show_config: true,
            show_labels: false,
            status: "Searching for attached boards…".to_owned(),
            scroll: SmoothScrollHandle::default(),
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            _subscriptions: vec![addr_sub],
        };
        panel.refresh_devices(cx);
        panel
    }

    #[cfg(test)]
    pub(crate) fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    #[cfg(test)]
    pub(crate) fn status(&self) -> &str {
        &self.status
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
            return;
        }
        #[cfg(not(test))]
        {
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

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = stop.clone();
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        let watched = self.watched_addresses();
        let collecting = self.collecting_values;
        thread::spawn(move || {
            register_worker(
                board,
                index,
                baud,
                watched,
                collecting,
                thread_stop,
                cmd_rx,
                event_tx,
            )
        });
        self.connection = Some(RegisterConnection {
            stop,
            tx: cmd_tx,
            #[cfg(test)]
            test_harness: None,
        });
        self.status = "Connected".to_owned();
        self.listen_for_events(event_rx, cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn connect_with_device(
        &mut self,
        device: Box<dyn alchitry_interface::SerialDevice>,
        cx: &mut Context<Self>,
    ) {
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        let watched = self.watched_addresses();
        let collecting = self.collecting_values;
        self.connection = Some(RegisterConnection {
            stop,
            tx: cmd_tx,
            test_harness: Some(TestWorkerHarness {
                device,
                watched,
                collecting,
                time_origin: std::time::Instant::now(),
                commands: cmd_rx,
                event_tx,
                event_rx,
            }),
        });
        self.status = "Connected".to_owned();
        self.notify_tab_group(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn step_test_device(&mut self, cx: &mut Context<Self>) {
        let events = {
            let Some(connection) = self.connection.as_mut() else {
                return;
            };
            let Some(harness) = connection.test_harness.as_mut() else {
                return;
            };
            if let Err(error) = worker::step_worker(
                harness.device.as_mut(),
                &mut harness.watched,
                &mut harness.collecting,
                &mut harness.time_origin,
                &connection.stop,
                &harness.commands,
                &harness.event_tx,
            ) {
                let _ = harness.event_tx.send_blocking(RegisterEvent::Error(error));
                let _ = harness.event_tx.send_blocking(RegisterEvent::Closed);
            }
            let mut drained = Vec::new();
            while let Ok(event) = harness.event_rx.try_recv() {
                drained.push(event);
            }
            drained
        };
        for event in events {
            self.apply_event(event, cx);
        }
        cx.notify();
    }

    pub(crate) fn disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
        for row in &mut self.rows {
            row.running = false;
        }
        self.status = "Disconnected".to_owned();
        self.notify_tab_group(cx);
        cx.notify();
    }

    fn apply_event(&mut self, event: RegisterEvent, cx: &mut Context<Self>) -> bool {
        match event {
            RegisterEvent::ReadComplete { address, result } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
                    row.running = false;
                    match result {
                        Ok(value) => {
                            row.value_state = row.value_state.with_new_value(value);
                            row.needs_value_sync = true;
                        }
                        Err(error) => {
                            self.status = error;
                        }
                    }
                }
                false
            }
            RegisterEvent::WriteComplete { address, result } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
                    row.running = false;
                }
                if let Err(error) = result {
                    self.status = error;
                }
                false
            }
            RegisterEvent::BatchData { samples, elapsed_s } => {
                for (address, value) in samples {
                    if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
                        row.graph_data.borrow_mut().push(elapsed_s, value);
                        row.value_state = row.value_state.with_new_value(value);
                        row.needs_value_sync = true;
                    }
                }
                false
            }
            RegisterEvent::Error(error) => {
                if let Some(connection) = self.connection.take() {
                    connection.stop.store(true, Ordering::Relaxed);
                }
                for row in &mut self.rows {
                    row.running = false;
                }
                self.status = error;
                self.notify_tab_group(cx);
                true
            }
            RegisterEvent::Closed => {
                if self.connection.take().is_some() {
                    self.status = "Disconnected".to_owned();
                }
                for row in &mut self.rows {
                    row.running = false;
                }
                self.notify_tab_group(cx);
                true
            }
        }
    }

    fn listen_for_events(
        &self,
        receiver: async_channel::Receiver<RegisterEvent>,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            while let Ok(first) = receiver.recv().await {
                let mut batch = vec![first];
                while let Ok(next) = receiver.try_recv() {
                    batch.push(next);
                    if batch.len() >= 128 {
                        break;
                    }
                }
                let mut closed = false;
                let result = panel.update(cx, |panel, cx| {
                    for event in batch {
                        if panel.apply_event(event, cx) {
                            closed = true;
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

    fn watched_addresses(&self) -> Vec<u32> {
        self.rows
            .iter()
            .filter(|row| row.watching)
            .map(|row| row.address)
            .collect()
    }

    fn sync_watch_state(&self) {
        if let Some(connection) = &self.connection {
            let _ = connection.tx.try_send(RegisterCommand::UpdateWatch {
                addresses: self.watched_addresses(),
                collecting: self.collecting_values,
            });
        }
    }

    fn can_add_address(&self) -> bool {
        if !self.address_state.valid {
            return false;
        }
        let address = self.address_state.value as u32;
        self.rows.iter().all(|row| row.address != address)
    }

    pub(crate) fn add_current_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_add_address() {
            return;
        }
        let address = self.address_state.value as u32;
        self.add_register(address, window, cx);
    }

    pub(crate) fn add_register(
        &mut self,
        address: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rows.iter().any(|row| row.address == address) {
            return;
        }
        let label_input = cx.new(|cx| InputState::new(window, cx).placeholder("Label"));
        let value_state = NumberFieldState::new(0, 0, false, Radix::Decimal);
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        value_input.update(cx, |input, cx| {
            input.set_value(value_state.text.clone(), window, cx);
        });
        let frac_bits_input = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        frac_bits_input.update(cx, |input, cx| {
            input.set_value("0", window, cx);
        });

        let val_sub = cx.subscribe_in(
            &value_input,
            window,
            move |this, input, event: &InputEvent, _, cx| {
                let Some(row) = this.rows.iter_mut().find(|row| row.address == address) else {
                    return;
                };
                match event {
                    InputEvent::Change => {
                        let raw = input.read(cx).value().to_string();
                        if raw != row.value_state.text {
                            row.value_state.set_text(raw);
                            if input.read(cx).value().as_ref() != row.value_state.text {
                                row.needs_value_sync = true;
                            }
                            cx.notify();
                        }
                    }
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        row.value_state.reformat();
                        row.needs_value_sync = true;
                        cx.notify();
                    }
                    InputEvent::Focus => {}
                }
            },
        );

        let frac_sub = cx.subscribe_in(
            &frac_bits_input,
            window,
            move |this, input, event: &InputEvent, _, cx| {
                let Some(row) = this.rows.iter_mut().find(|row| row.address == address) else {
                    return;
                };
                match event {
                    InputEvent::Change => {
                        let raw = input.read(cx).value().to_string();
                        match raw.trim().parse::<u32>() {
                            Ok(bits) if bits <= MAX_FRACTIONAL_BITS => {
                                row.frac_bits_valid = true;
                                if bits != row.value_state.fractional_bits {
                                    row.value_state.set_fractional_bits(bits);
                                    row.needs_value_sync = true;
                                }
                            }
                            _ => {
                                row.frac_bits_valid = false;
                            }
                        }
                        cx.notify();
                    }
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        if !row.frac_bits_valid {
                            row.frac_bits_valid = true;
                            row.needs_frac_sync = true;
                            cx.notify();
                        }
                    }
                    InputEvent::Focus => {}
                }
            },
        );

        self.rows.push(RegisterRowState {
            address,
            label_input,
            value_input,
            frac_bits_input,
            value_state,
            frac_bits_valid: true,
            running: false,
            watching: false,
            show_graph: false,
            graph_data: Rc::new(RefCell::new(RealtimeGraphData::default())),
            graph_interaction: Rc::new(RefCell::new(DragPanInteraction::default())),
            needs_value_sync: false,
            needs_frac_sync: false,
            _subscriptions: vec![val_sub, frac_sub],
        });
        cx.notify();
    }

    pub(crate) fn remove_register(&mut self, address: u32, cx: &mut Context<Self>) {
        self.rows.retain(|row| row.address != address);
        self.graph_link.borrow_mut().remove_data_range(address);
        if !self.rows.iter().any(|row| row.watching) {
            self.collecting_values = false;
        }
        self.sync_watch_state();
        cx.notify();
    }

    pub(crate) fn reorder_row(
        &mut self,
        dragged_address: u32,
        target_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(from_index) = self
            .rows
            .iter()
            .position(|row| row.address == dragged_address)
        else {
            return;
        };
        if from_index == target_index || target_index >= self.rows.len() {
            return;
        }
        let row = self.rows.remove(from_index);
        self.rows.insert(target_index, row);
        cx.notify();
    }

    pub(crate) fn trigger_read(&mut self, address: u32, cx: &mut Context<Self>) {
        let Some(connection) = &self.connection else {
            return;
        };
        let Some(row) = self.rows.iter_mut().find(|row| row.address == address) else {
            return;
        };
        if row.running {
            return;
        }
        row.running = true;
        if connection
            .tx
            .try_send(RegisterCommand::Read { address })
            .is_err()
        {
            row.running = false;
        }
        cx.notify();
    }

    pub(crate) fn trigger_write(&mut self, address: u32, cx: &mut Context<Self>) {
        let Some(connection) = &self.connection else {
            return;
        };
        let Some(row) = self.rows.iter_mut().find(|row| row.address == address) else {
            return;
        };
        if row.running || !row.value_state.valid {
            return;
        }
        let value = row.value_state.value;
        row.running = true;
        if connection
            .tx
            .try_send(RegisterCommand::Write { address, value })
            .is_err()
        {
            row.running = false;
        }
        cx.notify();
    }

    pub(crate) fn toggle_watch(&mut self, address: u32, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter_mut().find(|row| row.address == address) else {
            return;
        };
        row.watching = !row.watching;
        if row.watching {
            self.collecting_values = true;
        } else if !self.rows.iter().any(|row| row.watching) {
            self.collecting_values = false;
        }
        self.sync_watch_state();
        cx.notify();
    }

    pub(crate) fn toggle_graph(&mut self, address: u32, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter_mut().find(|row| row.address == address) else {
            return;
        };
        row.show_graph = !row.show_graph;
        if !row.show_graph {
            self.graph_link.borrow_mut().remove_data_range(address);
        }
        cx.notify();
    }

    pub(crate) fn toggle_collecting(&mut self, cx: &mut Context<Self>) {
        self.collecting_values = !self.collecting_values;
        self.sync_watch_state();
        cx.notify();
    }

    pub(crate) fn reset_all_data(&mut self, cx: &mut Context<Self>) {
        for row in &self.rows {
            row.graph_data.borrow_mut().clear();
        }
        self.graph_link.borrow_mut().clear();
        if let Some(connection) = &self.connection {
            let _ = connection.tx.try_send(RegisterCommand::ResetTime);
        }
        cx.notify();
    }

    fn set_address_radix(&mut self, radix: Radix, cx: &mut Context<Self>) {
        self.address_state.set_radix(radix);
        self.needs_address_sync = true;
        cx.notify();
    }

    fn set_row_radix(&mut self, address: u32, radix: Radix, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
            row.value_state.set_radix(radix);
            row.needs_value_sync = true;
            cx.notify();
        }
    }

    fn set_row_signed(&mut self, address: u32, signed: bool, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
            row.value_state.set_signed(signed);
            row.needs_value_sync = true;
            cx.notify();
        }
    }

    fn synchronize_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.needs_address_sync {
            self.needs_address_sync = false;
            let expected = self.address_state.text.clone();
            if self.address_input.read(cx).value().as_ref() != expected {
                self.address_input.update(cx, |input, cx| {
                    input.set_value(expected, window, cx);
                });
            }
        }
        for row in &mut self.rows {
            if row.needs_value_sync {
                row.needs_value_sync = false;
                let expected = row.value_state.text.clone();
                if row.value_input.read(cx).value().as_ref() != expected {
                    row.value_input.update(cx, |input, cx| {
                        input.set_value(expected, window, cx);
                    });
                }
            }
            if row.needs_frac_sync {
                row.needs_frac_sync = false;
                let expected = row.value_state.fractional_bits.to_string();
                if row.frac_bits_input.read(cx).value().as_ref() != expected {
                    row.frac_bits_input.update(cx, |input, cx| {
                        input.set_value(expected, window, cx);
                    });
                }
            }
        }
    }

    fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }
}

impl Drop for RegisterInterfacePanel {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
    }
}

fn radix_selector(
    id_prefix: String,
    active_radix: Radix,
    cx: &App,
    on_select: impl Fn(Radix, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_0p5()
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Radix"),
        )
        .child(
            div()
                .flex()
                .items_center()
                .rounded_md()
                .bg(theme.muted.alpha(0.6))
                .border_1()
                .border_color(theme.border)
                .p(px(2.))
                .gap(px(2.))
                .children(Radix::ALL.into_iter().map(|radix| {
                    let active = radix == active_radix;
                    let on_select = on_select.clone();
                    let variant = if active {
                        ButtonCustomVariant::new(cx)
                            .color(theme.button_primary)
                            .foreground(theme.button_primary_foreground)
                            .hover(theme.button_primary_hover)
                            .hover_foreground(theme.button_primary_foreground)
                            .active(theme.button_primary_active)
                    } else {
                        ButtonCustomVariant::new(cx)
                            .color(transparent_black())
                            .foreground(theme.muted_foreground)
                            .hover(theme.foreground.alpha(0.08))
                            .hover_foreground(theme.foreground)
                            .active(theme.foreground.alpha(0.14))
                    };
                    Button::new(format!("{id_prefix}-radix-{}", radix.prefix()))
                        .selected(active)
                        .toggled(active)
                        .custom(variant)
                        .rounded(ButtonRounded::Small)
                        .px_2()
                        .h(px(22.))
                        .label(radix.prefix())
                        .tooltip(radix.name())
                        .on_click(move |_, window, cx| on_select(radix, window, cx))
                })),
        )
}

fn labeled_field(
    label: &'static str,
    width: Pixels,
    invalid: bool,
    child: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .w(width)
        .child(
            div()
                .text_xs()
                .text_color(if invalid {
                    theme.danger
                } else {
                    theme.muted_foreground
                })
                .child(label),
        )
        .child(
            div()
                .rounded_md()
                .when(invalid, |this| this.border_1().border_color(theme.danger))
                .child(child),
        )
}

impl Render for RegisterInterfacePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.synchronize_inputs(window, cx);
        let theme = cx.theme().clone();
        let connected = self.connection.is_some();
        let devices = self.devices.clone();
        let selected = self.selected_device;
        let panel_entity = cx.entity();
        let device_label = selected
            .map(|(board, index)| format!("{} · {}", board.name(), index + 1))
            .unwrap_or_else(|| "No device".to_owned());

        let can_add = self.can_add_address();
        let duplicate_address =
            self.address_state.valid && !can_add;
        let addr_value = self.address_state.value as u32;
        let any_watching = self.rows.iter().any(|row| row.watching);
        let collecting = self.collecting_values;
        let show_labels = self.show_labels;
        let show_config = self.show_config;
        let address_radix = self.address_state.radix;

        let address_input_view = {
            let mut input = Input::new(&self.address_input);
            if address_radix != Radix::Decimal {
                input = input.prefix(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(address_radix.prefix()),
                );
            }
            input
        };

        let mut add_btn = Button::new("register-add-address")
            .label("Add Address")
            .outline()
            .disabled(!can_add)
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.add_current_address(window, cx);
            }));
        if duplicate_address {
            add_btn = add_btn.tooltip(format!("Address \"{addr_value}\" is already in use."));
        }

        let toolbar = div()
            .flex()
            .flex_wrap()
            .items_end()
            .gap_3()
            .px_3()
            .py_2()
            .bg(theme.tab_active)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Device"),
                    )
                    .child(
                        Button::new("register-device-selector")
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
                    ),
            )
            .child(labeled_field(
                "Baud Rate",
                px(116.),
                false,
                Input::new(&self.baud_input).disabled(connected),
                cx,
            ))
            .child(
                Button::new("register-connect-toggle")
                    .icon(Icon::default().path(if connected {
                        "alchitry/icons/link-off.svg"
                    } else {
                        "alchitry/icons/link.svg"
                    }))
                    .tooltip(if connected { "Disconnect" } else { "Connect" })
                    .accessibility_label(if connected { "Disconnect" } else { "Connect" })
                    .when(connected, |button| {
                        button.on_click(cx.listener(|panel, _, _, cx| panel.disconnect(cx)))
                    })
                    .when(!connected, |button| {
                        button
                            .primary()
                            .on_click(cx.listener(|panel, _, _, cx| panel.connect(cx)))
                    }),
            )
            .child(radix_selector(
                "register-address".to_owned(),
                address_radix,
                cx,
                {
                    let view = cx.entity().downgrade();
                    move |radix, _, cx| {
                        let _ = view.update(cx, |panel, cx| panel.set_address_radix(radix, cx));
                    }
                },
            ))
            .child(labeled_field(
                "Address",
                px(136.),
                !self.address_state.valid,
                address_input_view,
                cx,
            ))
            .child(add_btn)
            .child(
                toggle_icon_button(
                    "register-toggle-labels",
                    Icon::default().path("alchitry/icons/label.svg"),
                    "Show Labels",
                    show_labels,
                    cx,
                )
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.show_labels = !panel.show_labels;
                    cx.notify();
                })),
            )
            .child(
                toggle_icon_button(
                    "register-toggle-config",
                    Icon::default().path("alchitry/icons/gear.svg"),
                    "Show Configuration",
                    show_config,
                    cx,
                )
                .on_click(cx.listener(|panel, _, _, cx| {
                    panel.show_config = !panel.show_config;
                    cx.notify();
                })),
            )
            .when(any_watching, |bar| {
                bar.child(
                    toggle_icon_button(
                        "register-toggle-collecting",
                        Icon::default().path(if collecting {
                            "alchitry/icons/pause.svg"
                        } else {
                            "alchitry/icons/play.svg"
                        }),
                        if collecting { "Pause" } else { "Start" },
                        collecting,
                        cx,
                    )
                    .disabled(!connected)
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.toggle_collecting(cx);
                    })),
                )
                .child(
                    toggle_icon_button(
                        "register-reset-data",
                        Icon::default().path("alchitry/icons/replay.svg"),
                        "Reset",
                        false,
                        cx,
                    )
                    .on_click(cx.listener(|panel, _, _, cx| {
                        panel.reset_all_data(cx);
                    })),
                )
            })
            .child(
                div()
                    .id("register-interface-status")
                    .test_support()
                    .flex_1()
                    .min_w(px(120.))
                    .text_right()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(self.status.clone()),
            );

        let panel_weak = cx.entity().downgrade();
        let row_elements = self.rows.iter().enumerate().map(|(row_index, row)| {
            let address = row.address;
            let row_radix = row.value_state.radix;
            let row_signed = row.value_state.signed;
            let row_frac_bits = row.value_state.fractional_bits;
            let row_valid = row.value_state.valid;
            let frac_valid = row.frac_bits_valid;
            let running = row.running;
            let watching = row.watching;
            let show_graph = row.show_graph;
            let label_preview = row.label_input.read(cx).value().to_string();

            let mut value_input_view = Input::new(&row.value_input).disabled(running);
            if row_radix != Radix::Decimal {
                value_input_view = value_input_view.prefix(
                    div()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(row_radix.prefix()),
                );
            }

            let on_graph_change: Rc<dyn Fn(&mut App)> = {
                let view = panel_weak.clone();
                Rc::new(move |cx| {
                    let _ = view.update(cx, |_, cx| cx.notify());
                })
            };

            div()
                .id(("register-row", usize::try_from(address).unwrap_or(row_index)))
                .test_support()
                .w_full()
                .flex()
                .flex_row()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.muted.alpha(0.14))
                .drag_over::<DragRegisterRow>(|this, _, _, cx| {
                    this.border_t_2().border_color(cx.theme().primary)
                })
                .on_drop(cx.listener(move |panel, drag: &DragRegisterRow, _, cx| {
                    panel.reorder_row(drag.address, row_index, cx);
                }))
                .child(
                    div()
                        .id(("register-drag-handle", row_index))
                        .w(px(36.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_grab()
                        .text_color(theme.muted_foreground.alpha(0.75))
                        .hover(|this| this.text_color(theme.foreground))
                        .on_drag(DragRegisterRow { address }, move |drag, _, _, cx| {
                            cx.new(|_| DragRowPreview {
                                address: drag.address,
                                label: label_preview.clone(),
                            })
                        })
                        .child(
                            Icon::default()
                                .path("alchitry/icons/drag_indicator.svg")
                                .size_4(),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_end()
                                .gap_3()
                                .py_2p5()
                                .pr_3()
                                .child(
                                    div()
                                        .w(px(195.))
                                        .flex_none()
                                        .flex()
                                        .items_baseline()
                                        .gap_1p5()
                                        .pb_1()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_sm()
                                        .child(
                                            div()
                                                .font_semibold()
                                                .child(format!("Address: {address}")),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(format!("0x{address:08X}")),
                                        ),
                                )
                                .when(show_labels, |this| {
                                    this.child(labeled_field(
                                        "Label",
                                        px(150.),
                                        false,
                                        Input::new(&row.label_input),
                                        cx,
                                    ))
                                })
                                .when(show_config, |this| {
                                    this.child(radix_selector(
                                        format!("register-row-{address}"),
                                        row_radix,
                                        cx,
                                        {
                                            let view = panel_weak.clone();
                                            move |radix, _, cx| {
                                                let _ = view.update(cx, |panel, cx| {
                                                    panel.set_row_radix(address, radix, cx);
                                                });
                                            }
                                        },
                                    ))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_1p5()
                                            .pb_1()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child("Signed:"),
                                            )
                                            .child(
                                                Switch::new(("register-signed", address as usize))
                                                    .checked(row_signed)
                                                    .accessibility_label(format!(
                                                        "Signed for address {address}"
                                                    ))
                                                    .on_click({
                                                        let view = panel_weak.clone();
                                                        move |checked, _, cx| {
                                                            let checked = *checked;
                                                            let _ = view.update(cx, |panel, cx| {
                                                                panel.set_row_signed(
                                                                    address, checked, cx,
                                                                );
                                                            });
                                                        }
                                                    }),
                                            ),
                                    )
                                    .child(labeled_field(
                                        "Fractional Bits",
                                        px(108.),
                                        !frac_valid,
                                        Input::new(&row.frac_bits_input),
                                        cx,
                                    ))
                                })
                                .child(labeled_field(
                                    "Value",
                                    px(160.),
                                    !row_valid,
                                    value_input_view,
                                    cx,
                                ))
                                .child(
                                    Button::new(("register-read", address as usize))
                                        .label("Read")
                                        .outline()
                                        .disabled(!connected || running)
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            panel.trigger_read(address, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("register-write", address as usize))
                                        .label("Write")
                                        .outline()
                                        .disabled(!connected || running || !row_valid)
                                        .on_click(cx.listener(move |panel, _, _, cx| {
                                            panel.trigger_write(address, cx);
                                        })),
                                )
                                .child(
                                    toggle_icon_button(
                                        ("register-watch", address as usize),
                                        Icon::default().path("alchitry/icons/glasses.svg"),
                                        "Watch Register",
                                        watching,
                                        cx,
                                    )
                                    .disabled(running && !watching)
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.toggle_watch(address, cx);
                                    })),
                                )
                                .child(
                                    toggle_icon_button(
                                        ("register-graph", address as usize),
                                        Icon::default().path("alchitry/icons/chart.svg"),
                                        "Show Graph",
                                        show_graph,
                                        cx,
                                    )
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.toggle_graph(address, cx);
                                    })),
                                )
                                .child(div().flex_1())
                                .child(
                                    toggle_icon_button(
                                        ("register-remove", address as usize),
                                        Icon::default().path("alchitry/icons/close.svg"),
                                        "Remove Register",
                                        false,
                                        cx,
                                    )
                                    .on_click(cx.listener(move |panel, _, _, cx| {
                                        panel.remove_register(address, cx);
                                    })),
                                ),
                        )
                        .when(show_graph, |this| {
                            this.child(
                                div()
                                    .id(("register-graph-container", address as usize))
                                    .test_support()
                                    .w_full()
                                    .h(px(GRAPH_HEIGHT_PX))
                                    .pr_3()
                                    .pb_2p5()
                                    .child(
                                        div()
                                            .size_full()
                                            .rounded_sm()
                                            .overflow_hidden()
                                            .border_1()
                                            .border_color(theme.border)
                                            .child(RealtimeGraphCanvas {
                                                id: ElementId::Name(
                                                    format!("register-graph-canvas-{address}")
                                                        .into(),
                                                ),
                                                address,
                                                data: row.graph_data.clone(),
                                                link: self.graph_link.clone(),
                                                interaction: row.graph_interaction.clone(),
                                                radix: row_radix,
                                                signed: row_signed,
                                                fractional_bits: row_frac_bits,
                                                on_change: on_graph_change,
                                            }),
                                    ),
                            )
                        }),
                )
        });

        let body: AnyElement = if self.rows.is_empty() {
            div()
                .id("register-interface-empty")
                .test_support()
                .flex_1()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Add a register address above to read, write, monitor, and plot live register values.")
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("register-rows-scroll")
                        .size_full()
                        .flex()
                        .flex_col()
                        .overflow_y_scroll()
                        .restrict_scroll_to_axis()
                        .children(row_elements)
                        .smooth_scroll(&self.scroll),
                )
                .vertical_scrollbar(self.scroll.scroll_handle())
                .into_any_element()
        };

        div()
            .id("register-interface-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(toolbar)
            .child(body)
    }
}
