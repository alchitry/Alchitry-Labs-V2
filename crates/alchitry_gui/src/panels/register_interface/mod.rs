mod bitfield;
mod export;
mod graph;
mod number;
mod persistence;
mod worker;

use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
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
use gpui_base::{Switch as BaseSwitch, SwitchThumb, SwitchTrack, motion::spring};
use gpui_kit::{
    base::{Disableable, Selectable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Colorize, Icon, Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonRounded, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        scroll::{ScrollableElement, ScrollbarAxis},
    },
    prelude::FluentBuilder as _,
    *,
};
use rfd::AsyncFileDialog;

use crate::{
    services::settings::{load_project_workspace, update_project_workspace},
    ui::{
        ActiveReorderDrag, BoundsObserver, DragSessionListener, MultiSliderOption,
        ReorderBoundsRegistry, SmoothScrollExt, SmoothScrollHandle, VisibilityTransition,
        animated_visibility, fading_tab_close_button, multi_slider, tab_close_button,
        toggle_button, toggle_icon_button, waveform_graph::DragPanInteraction,
    },
    workspace::{SharedWorkspace, WorkspaceShell},
};

use bitfield::render_bitfield_strip;
use export::{CsvExportSeries, default_csv_filename, write_all_graphs_csv, write_row_samples_csv};
pub(crate) use graph::{GraphLinkState, RealtimeGraphCanvas, RealtimeGraphData};
pub(crate) use number::{MAX_FRACTIONAL_BITS, NumberFieldState, Radix};
pub(crate) use persistence::{
    REGISTER_MAP_VERSION, RegisterMapFile, SavedRegisterEntry, normalize_register_map,
};
use persistence::{load_register_map_from_path, save_register_map_to_path};
use worker::{RegisterCommand, RegisterEvent, register_worker};

#[cfg(test)]
pub(crate) fn test_switch_colors(
    progress: f32,
    disabled: bool,
    theme: &gpui_kit::component::Theme,
) -> (Hsla, Hsla) {
    switch_colors(progress, disabled, theme)
}

const DEFAULT_BAUD_RATE: u32 = 1_000_000;
const GRAPH_HEIGHT_PX: f32 = 160.0;
const GRAPH_HEADER_HEIGHT_PX: f32 = 28.0;

#[cfg(test)]
pub(crate) type TestRegisterConnectHook = Rc<
    RefCell<
        dyn FnMut(Board, usize, u32) -> Result<Box<dyn alchitry_interface::SerialDevice>, String>,
    >,
>;

struct RegisterConnection {
    id: u64,
    board: Board,
    index: usize,
    baud: u32,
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

struct RowRenderSnapshot {
    address: u32,
    label: String,
    label_input: Entity<InputState>,
    value_input: Entity<InputState>,
    frac_bits_input: Entity<InputState>,
    raw_value: i32,
    radix: Radix,
    signed: bool,
    frac_bits: u32,
    valid: bool,
    frac_valid: bool,
    running: bool,
    watching: bool,
    show_graph: bool,
    show_bits: bool,
    graph_data: Rc<RefCell<RealtimeGraphData>>,
    graph_interaction: Rc<RefCell<DragPanInteraction>>,
}

pub(crate) struct RegisterRowState {
    pub(crate) address: u32,
    pub(crate) label: String,
    pub(crate) label_input: Entity<InputState>,
    pub(crate) value_input: Entity<InputState>,
    pub(crate) frac_bits_input: Entity<InputState>,
    pub(crate) value_state: NumberFieldState,
    pub(crate) frac_bits_valid: bool,
    pub(crate) running: bool,
    pub(crate) watching: bool,
    pub(crate) show_graph: bool,
    pub(crate) show_bits: bool,
    pub(crate) graph_data: Rc<RefCell<RealtimeGraphData>>,
    pub(crate) graph_interaction: Rc<RefCell<DragPanInteraction>>,
    needs_value_sync: bool,
    needs_frac_sync: bool,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct RegisterInterfacePanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    loaded_project_root: Option<PathBuf>,
    shell: WeakEntity<WorkspaceShell>,
    baud_input: Entity<InputState>,
    address_input: Entity<InputState>,
    address_state: NumberFieldState,
    needs_address_sync: bool,
    devices: Vec<(Board, usize)>,
    selected_device: Option<(Board, usize)>,
    connection: Option<RegisterConnection>,
    next_connection_id: u64,
    pub(crate) rows: Vec<RegisterRowState>,
    pub(crate) graph_link: Rc<RefCell<GraphLinkState>>,
    pub(crate) collecting_values: bool,
    pub(crate) show_config: bool,
    pub(crate) show_labels: bool,
    auto_reconnect_on_load: bool,
    paused_for_load: Option<(Board, usize, u32)>,
    status: String,
    toolbar_scroll: SmoothScrollHandle,
    scroll: SmoothScrollHandle,
    drag: Option<ActiveReorderDrag<u32>>,
    drag_bounds: ReorderBoundsRegistry<u32>,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    _subscriptions: Vec<Subscription>,
    #[cfg(test)]
    pub(crate) test_connect_hook: Option<TestRegisterConnectHook>,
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
        shared: SharedWorkspace,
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

        let initial_project_root = project_root_from_shared(&shared);
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            shared,
            loaded_project_root: initial_project_root.clone(),
            shell,
            baud_input,
            address_input,
            address_state,
            needs_address_sync: false,
            devices: Vec::new(),
            selected_device: None,
            connection: None,
            next_connection_id: 0,
            rows: Vec::new(),
            graph_link: Rc::new(RefCell::new(GraphLinkState::default())),
            collecting_values: false,
            show_config: true,
            show_labels: false,
            auto_reconnect_on_load: true,
            paused_for_load: None,
            status: "Searching for attached boards…".to_owned(),
            toolbar_scroll: SmoothScrollHandle::default(),
            scroll: SmoothScrollHandle::default(),
            drag: None,
            drag_bounds: ReorderBoundsRegistry::default(),
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            _subscriptions: vec![addr_sub],
            #[cfg(test)]
            test_connect_hook: None,
        };
        panel.refresh_devices(cx);
        if let Some(root) = initial_project_root {
            match load_project_workspace(&root) {
                Ok(Some(workspace)) => {
                    if let Some(map) = workspace.register_interface {
                        panel.apply_register_map(map, false, window, cx);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    panel.status = format!("Failed to load workspace settings: {error}");
                }
            }
        }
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
    pub(crate) fn connect_for_test(&mut self, cx: &mut Context<Self>) {
        self.connect(cx);
    }

    #[cfg(test)]
    pub(crate) fn scroll_handle(&self) -> &ScrollHandle {
        self.scroll.scroll_handle()
    }

    #[cfg(test)]
    pub(crate) fn toolbar_scroll_handle(&self) -> &ScrollHandle {
        self.toolbar_scroll.scroll_handle()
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
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        let watched = self.watched_addresses();
        let collecting = self.collecting_values;

        #[cfg(test)]
        if let Some(hook) = self.test_connect_hook.clone() {
            match (hook.borrow_mut())(board, index, baud) {
                Ok(device) => {
                    self.connection = Some(RegisterConnection {
                        id: connection_id,
                        board,
                        index,
                        baud,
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
                    self.status = connected_status.to_owned();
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
            id: connection_id,
            board,
            index,
            baud,
            stop,
            tx: cmd_tx,
            #[cfg(test)]
            test_harness: None,
        });
        self.status = connected_status.to_owned();
        self.listen_for_events(connection_id, event_rx, cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn connect_with_device(
        &mut self,
        device: Box<dyn alchitry_interface::SerialDevice>,
        cx: &mut Context<Self>,
    ) {
        self.paused_for_load = None;
        if let Some(previous) = self.connection.take() {
            previous.stop.store(true, Ordering::Relaxed);
        }
        let (board, index) = self.selected_device.unwrap_or((Board::Au, 0));
        let baud = self
            .baud_input
            .read(cx)
            .value()
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_BAUD_RATE);
        self.next_connection_id = self.next_connection_id.wrapping_add(1);
        let connection_id = self.next_connection_id;
        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        let watched = self.watched_addresses();
        let collecting = self.collecting_values;
        self.connection = Some(RegisterConnection {
            id: connection_id,
            board,
            index,
            baud,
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
        self.paused_for_load = None;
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

    pub(crate) fn pause_for_load(&mut self, cx: &mut Context<Self>) {
        if !self.auto_reconnect_on_load {
            return;
        }
        let Some(connection) = self.connection.take() else {
            return;
        };
        connection.stop.store(true, Ordering::Relaxed);
        for row in &mut self.rows {
            row.running = false;
        }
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

    fn toggle_auto_reconnect(&mut self, cx: &mut Context<Self>) {
        self.auto_reconnect_on_load = !self.auto_reconnect_on_load;
        if !self.auto_reconnect_on_load && self.paused_for_load.take().is_some() {
            self.status = "Disconnected".to_owned();
        }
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
        connection_id: u64,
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
                    for event in batch {
                        if panel.apply_event(event, cx) {
                            closed = true;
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
        self.add_register_entry(SavedRegisterEntry::new(address), true, window, cx);
    }

    fn add_register_entry(
        &mut self,
        entry: SavedRegisterEntry,
        auto_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let address = entry.address;
        if self.rows.iter().any(|row| row.address == address) {
            return;
        }
        let initial_label = entry.label;
        let label_input = cx.new(|cx| InputState::new(window, cx).placeholder("Label"));
        if !initial_label.is_empty() {
            label_input.update(cx, |input, cx| {
                input.set_value(initial_label.clone(), window, cx);
            });
        }

        let frac_bits = entry.frac_bits.min(MAX_FRACTIONAL_BITS);
        let value_state = NumberFieldState::new(0, frac_bits, entry.signed, entry.radix);
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        value_input.update(cx, |input, cx| {
            input.set_value(value_state.text.clone(), window, cx);
        });
        let frac_bits_input = cx.new(|cx| InputState::new(window, cx).placeholder("0"));
        frac_bits_input.update(cx, |input, cx| {
            input.set_value(frac_bits.to_string(), window, cx);
        });

        let label_sub = cx.subscribe_in(
            &label_input,
            window,
            move |this, input, event: &InputEvent, _, cx| {
                let changed = {
                    let Some(row) = this.rows.iter_mut().find(|row| row.address == address) else {
                        return;
                    };
                    match event {
                        InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. } => {
                            let raw = input.read(cx).value().to_string();
                            if raw != row.label {
                                row.label = raw;
                                true
                            } else {
                                false
                            }
                        }
                        InputEvent::Focus => false,
                    }
                };
                if changed {
                    this.auto_save_project_map(cx);
                    cx.notify();
                }
            },
        );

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
                let (changed, should_notify) = {
                    let Some(row) = this.rows.iter_mut().find(|row| row.address == address) else {
                        return;
                    };
                    match event {
                        InputEvent::Change => {
                            let raw = input.read(cx).value().to_string();
                            let mut changed = false;
                            match raw.trim().parse::<u32>() {
                                Ok(bits) if bits <= MAX_FRACTIONAL_BITS => {
                                    row.frac_bits_valid = true;
                                    if bits != row.value_state.fractional_bits {
                                        row.value_state.set_fractional_bits(bits);
                                        row.needs_value_sync = true;
                                        changed = true;
                                    }
                                }
                                _ => {
                                    row.frac_bits_valid = false;
                                }
                            }
                            (changed, true)
                        }
                        InputEvent::Blur | InputEvent::PressEnter { .. } => {
                            if !row.frac_bits_valid {
                                row.frac_bits_valid = true;
                                row.needs_frac_sync = true;
                                (false, true)
                            } else {
                                (false, false)
                            }
                        }
                        InputEvent::Focus => (false, false),
                    }
                };
                if changed {
                    this.auto_save_project_map(cx);
                }
                if should_notify {
                    cx.notify();
                }
            },
        );

        self.rows.push(RegisterRowState {
            address,
            label: initial_label,
            label_input,
            value_input,
            frac_bits_input,
            value_state,
            frac_bits_valid: true,
            running: false,
            watching: entry.watching,
            show_graph: entry.show_graph,
            show_bits: entry.show_bits,
            graph_data: Rc::new(RefCell::new(RealtimeGraphData::default())),
            graph_interaction: Rc::new(RefCell::new(DragPanInteraction::default())),
            needs_value_sync: false,
            needs_frac_sync: false,
            _subscriptions: vec![label_sub, val_sub, frac_sub],
        });
        if auto_save {
            self.auto_save_project_map(cx);
        }
        cx.notify();
    }

    pub(crate) fn remove_register(&mut self, address: u32, cx: &mut Context<Self>) {
        if self.drag.as_ref().is_some_and(|drag| drag.key == address) {
            self.drag = None;
        }
        self.rows.retain(|row| row.address != address);
        self.drag_bounds.rows.borrow_mut().remove(&address);
        self.graph_link.borrow_mut().remove_data_range(address);
        if !self.rows.iter().any(|row| row.watching) {
            self.collecting_values = false;
        }
        self.sync_watch_state();
        self.auto_save_project_map(cx);
        cx.notify();
    }

    pub(crate) fn clear_all_registers(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        self.rows.clear();
        self.drag_bounds.rows.borrow_mut().clear();
        self.drag_bounds.clear_slots();
        self.graph_link.borrow_mut().clear();
        self.collecting_values = false;
        self.sync_watch_state();
        self.auto_save_project_map(cx);
        self.status = "Cleared all registers".to_owned();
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
        let row = self.rows.remove(from_index);
        let insert_at = target_index.min(self.rows.len());
        self.rows.insert(insert_at, row);
        self.auto_save_project_map(cx);
        cx.notify();
    }

    pub(crate) fn start_drag(&mut self, address: u32, pointer_y: Pixels, cx: &mut Context<Self>) {
        if self.drag.is_some() || self.rows.len() <= 1 {
            return;
        }
        if !self.rows.iter().any(|row| row.address == address) {
            return;
        }
        let Some(row_bounds) = self.drag_bounds.rows.borrow().get(&address).copied() else {
            return;
        };
        let viewport_bounds = self.drag_bounds.viewport.get();
        let now = cx.background_executor().now();
        self.drag_bounds.clear_slots();
        self.drag = Some(ActiveReorderDrag::start(
            address,
            self.rows.len().saturating_sub(1),
            row_bounds,
            viewport_bounds,
            pointer_y,
            now,
        ));
        cx.notify();
    }

    pub(crate) fn update_drag_pointer(&mut self, pointer_y: Pixels, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        if !drag.is_dragging() {
            return;
        }
        let now = cx.background_executor().now();
        let viewport_bounds = self.drag_bounds.viewport.get();
        let slots = self.drag_bounds.slots.borrow();
        drag.update_pointer(pointer_y, viewport_bounds, &slots, now);
        cx.notify();
    }

    pub(crate) fn finish_drag(&mut self, cancel: bool, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        if !drag.is_dragging() {
            return;
        }
        let now = cx.background_executor().now();
        let viewport_bounds = self.drag_bounds.viewport.get();
        let slots = self.drag_bounds.slots.borrow();
        let orig_bounds = self.drag_bounds.rows.borrow().get(&drag.key).copied();
        drag.begin_settle(viewport_bounds, &slots, orig_bounds, cancel, now);
        cx.notify();
    }

    fn advance_drag_settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let finished = self
            .drag
            .as_ref()
            .and_then(|drag| drag.finished_settle(now).map(|slot| (drag.key, slot)));
        if let Some((key, commit_slot)) = finished {
            self.drag = None;
            self.drag_bounds.clear_slots();
            if let Some(slot) = commit_slot {
                self.reorder_row(key, slot, cx);
            }
            return;
        }
        if self
            .drag
            .as_ref()
            .is_some_and(|drag| drag.is_animating(now))
        {
            window.request_animation_frame();
        }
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
        self.auto_save_project_map(cx);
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
        self.auto_save_project_map(cx);
        cx.notify();
    }

    pub(crate) fn toggle_bits(&mut self, address: u32, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter_mut().find(|row| row.address == address) else {
            return;
        };
        row.show_bits = !row.show_bits;
        self.auto_save_project_map(cx);
        cx.notify();
    }

    pub(crate) fn toggle_register_bit(&mut self, address: u32, bit: u32, cx: &mut Context<Self>) {
        if bit >= 32 {
            return;
        }
        let updated = {
            let Some(row) = self.rows.iter_mut().find(|row| row.address == address) else {
                return;
            };
            if row.running {
                return;
            }
            row.value_state.toggle_bit(bit);
            row.needs_value_sync = true;
            true
        };
        if updated {
            if self.connection.is_some() {
                self.trigger_write(address, cx);
            } else {
                cx.notify();
            }
        }
    }

    pub(crate) fn toggle_labels(&mut self, cx: &mut Context<Self>) {
        self.show_labels = !self.show_labels;
        self.auto_save_project_map(cx);
        cx.notify();
    }

    pub(crate) fn toggle_config(&mut self, cx: &mut Context<Self>) {
        self.show_config = !self.show_config;
        self.auto_save_project_map(cx);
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
        self.auto_save_project_map(cx);
        cx.notify();
    }

    fn set_row_radix(&mut self, address: u32, radix: Radix, cx: &mut Context<Self>) {
        let changed = if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
            row.value_state.set_radix(radix);
            row.needs_value_sync = true;
            true
        } else {
            false
        };
        if changed {
            self.auto_save_project_map(cx);
            cx.notify();
        }
    }

    fn set_row_signed(&mut self, address: u32, signed: bool, cx: &mut Context<Self>) {
        let changed = if let Some(row) = self.rows.iter_mut().find(|row| row.address == address) {
            row.value_state.set_signed(signed);
            row.needs_value_sync = true;
            true
        } else {
            false
        };
        if changed {
            self.auto_save_project_map(cx);
            cx.notify();
        }
    }

    fn current_project_root(&self) -> Option<PathBuf> {
        project_root_from_shared(&self.shared)
    }

    pub(crate) fn snapshot_register_map(&self, cx: &App) -> RegisterMapFile {
        let registers = self
            .rows
            .iter()
            .map(|row| SavedRegisterEntry {
                address: row.address,
                label: row.label_input.read(cx).value().to_string(),
                radix: row.value_state.radix,
                signed: row.value_state.signed,
                frac_bits: row.value_state.fractional_bits,
                watching: row.watching,
                show_graph: row.show_graph,
                show_bits: row.show_bits,
            })
            .collect();
        RegisterMapFile {
            version: persistence::REGISTER_MAP_VERSION,
            show_labels: self.show_labels,
            show_config: self.show_config,
            address_radix: self.address_state.radix,
            registers,
        }
    }

    fn auto_save_project_map(&mut self, cx: &App) {
        let Some(root) = self.current_project_root() else {
            return;
        };
        let map = self.snapshot_register_map(cx);
        if let Err(error) = update_project_workspace(&root, |workspace| {
            workspace.register_interface = Some(map);
        }) {
            self.status = error;
        }
    }

    fn apply_register_map(
        &mut self,
        map: RegisterMapFile,
        auto_save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag = None;
        self.rows.clear();
        self.drag_bounds.rows.borrow_mut().clear();
        self.drag_bounds.clear_slots();
        self.graph_link.borrow_mut().clear();
        self.show_labels = map.show_labels;
        self.show_config = map.show_config;
        self.address_state.set_radix(map.address_radix);
        self.needs_address_sync = true;
        for entry in map.registers {
            self.add_register_entry(entry, false, window, cx);
        }
        self.collecting_values = self.rows.iter().any(|row| row.watching);
        self.sync_watch_state();
        if auto_save {
            self.auto_save_project_map(cx);
        }
        cx.notify();
    }

    pub(crate) fn reload_for_current_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_root = self.current_project_root();
        if current_root == self.loaded_project_root {
            return;
        }
        self.loaded_project_root = current_root.clone();
        if let Some(root) = current_root {
            match load_project_workspace(&root) {
                Ok(Some(workspace)) => {
                    self.apply_register_map(
                        workspace.register_interface.unwrap_or_default(),
                        false,
                        window,
                        cx,
                    );
                }
                Ok(None) => {
                    self.apply_register_map(RegisterMapFile::default(), false, window, cx);
                }
                Err(error) => {
                    self.status = format!("Failed to load workspace settings: {error}");
                    cx.notify();
                }
            }
        } else {
            self.apply_register_map(RegisterMapFile::default(), false, window, cx);
        }
    }

    pub(crate) fn save_map_to_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let map = self.snapshot_register_map(cx);
        let result = save_register_map_to_path(path, &map);
        match &result {
            Ok(()) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.status = format!("Saved register map to {name}");
            }
            Err(error) => {
                self.status = error.clone();
            }
        }
        cx.notify();
        result
    }

    pub(crate) fn load_map_from_path(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let map = match load_register_map_from_path(path) {
            Ok(map) => map,
            Err(error) => {
                self.status = error.clone();
                cx.notify();
                return Err(error);
            }
        };
        let count = map.registers.len();
        self.apply_register_map(map, true, window, cx);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.status = format!("Loaded {count} register(s) from {name}");
        cx.notify();
        Ok(())
    }

    fn prompt_save_map_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_dir = self.current_project_root();
        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new()
                .set_title("Save Register Map")
                .set_file_name("registers.json")
                .add_filter("Register Map (JSON)", &["json"]);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            let Some(file) = dialog.save_file().await else {
                return;
            };
            let path = file.path().to_path_buf();
            let _ = this.update(cx, |panel, cx| {
                let _ = panel.save_map_to_path(&path, cx);
            });
        })
        .detach();
    }

    fn prompt_load_map(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let default_dir = self.current_project_root();
        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new()
                .set_title("Load Register Map")
                .add_filter("Register Map (JSON)", &["json"]);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            let Some(file) = dialog.pick_file().await else {
                return;
            };
            let path = file.path().to_path_buf();
            let _ = this.update_in(cx, |panel, window, cx| {
                let _ = panel.load_map_from_path(&path, window, cx);
            });
        })
        .detach();
    }

    fn has_any_graph_samples(&self) -> bool {
        self.rows
            .iter()
            .any(|row| !row.graph_data.borrow().is_empty())
    }

    pub(crate) fn export_row_csv_to_path(
        &mut self,
        address: u32,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let Some(row) = self.rows.iter().find(|row| row.address == address) else {
            let error = format!("Register at address {address} not found");
            self.status = error.clone();
            cx.notify();
            return Err(error);
        };
        let data = row.graph_data.borrow();
        let result = write_row_samples_csv(
            path,
            data.points(),
            row.value_state.fractional_bits,
            row.value_state.signed,
            row.value_state.radix,
        );
        drop(data);
        match &result {
            Ok(count) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.status = format!("Exported {count} sample(s) to {name}");
            }
            Err(error) => {
                self.status = error.clone();
            }
        }
        cx.notify();
        result
    }

    pub(crate) fn export_all_graphs_csv_to_path(
        &mut self,
        path: &Path,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let owned: Vec<_> = self
            .rows
            .iter()
            .filter_map(|row| {
                let points = row.graph_data.borrow().points().to_vec();
                if points.is_empty() {
                    return None;
                }
                let label = row.label_input.read(cx).value().to_string();
                Some((
                    row.address,
                    label,
                    points,
                    row.value_state.fractional_bits,
                    row.value_state.signed,
                    row.value_state.radix,
                ))
            })
            .collect();
        let series: Vec<CsvExportSeries<'_>> = owned
            .iter()
            .map(
                |(address, label, points, fractional_bits, signed, radix)| CsvExportSeries {
                    address: *address,
                    label: label.as_str(),
                    points: points.as_slice(),
                    fractional_bits: *fractional_bits,
                    signed: *signed,
                    radix: *radix,
                },
            )
            .collect();
        let result = write_all_graphs_csv(path, &series);
        match &result {
            Ok(count) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.status = format!("Exported {count} sample(s) to {name}");
            }
            Err(error) => {
                self.status = error.clone();
            }
        }
        cx.notify();
        result
    }

    fn prompt_export_row_csv(&mut self, address: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.iter().find(|row| row.address == address) else {
            return;
        };
        if row.graph_data.borrow().is_empty() {
            return;
        }
        let filename = default_csv_filename(address, row.label_input.read(cx).value().as_ref());
        let default_dir = self.current_project_root();
        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new()
                .set_title("Export Register Graph to CSV")
                .set_file_name(filename)
                .add_filter("CSV", &["csv"]);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            let Some(file) = dialog.save_file().await else {
                return;
            };
            let path = file.path().to_path_buf();
            let _ = this.update(cx, |panel, cx| {
                let _ = panel.export_row_csv_to_path(address, &path, cx);
            });
        })
        .detach();
    }

    fn prompt_export_all_graphs_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_any_graph_samples() {
            return;
        }
        let default_dir = self.current_project_root();
        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new()
                .set_title("Export All Register Graphs to CSV")
                .set_file_name("register_graphs.csv")
                .add_filter("CSV", &["csv"]);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            let Some(file) = dialog.save_file().await else {
                return;
            };
            let path = file.path().to_path_buf();
            let _ = this.update(cx, |panel, cx| {
                let _ = panel.export_all_graphs_csv_to_path(&path, cx);
            });
        })
        .detach();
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

fn project_root_from_shared(shared: &SharedWorkspace) -> Option<PathBuf> {
    shared
        .session
        .borrow()
        .as_ref()
        .and_then(|session| session.info.path.parent().map(Path::to_path_buf))
}

impl Drop for RegisterInterfacePanel {
    fn drop(&mut self) {
        if let Some(connection) = self.connection.take() {
            connection.stop.store(true, Ordering::Relaxed);
        }
    }
}

fn switch_colors(
    progress: f32,
    disabled: bool,
    theme: &gpui_kit::component::Theme,
) -> (Hsla, Hsla) {
    let t = progress.clamp(0.0, 1.0);
    let mut track = theme.switch.mix(theme.primary, t);
    if disabled {
        track = track.alpha(0.5);
    }
    let thumb = theme.switch_thumb.mix(theme.primary_foreground, t);
    (track, thumb)
}

type SwitchChangeHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;

fn signed_switch(
    id: impl Into<ElementId>,
    checked: bool,
    disabled: bool,
    accessibility_label: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
    on_change: Option<SwitchChangeHandler>,
) -> AnyElement {
    let id: ElementId = id.into();
    let progress = spring(
        (id.clone(), "thumb"),
        if checked { 1.0_f32 } else { 0.0_f32 },
        cx.theme()
            .motion_tokens()
            .spring_move
            .with_travel(!disabled),
        window,
        cx,
    )
    .clamp(0.0, 1.0);

    let theme = cx.theme();
    let (track_bg, thumb_bg) = switch_colors(progress, disabled, theme);
    let bg_width = px(36.);
    let bg_height = px(20.);
    let thumb_size = px(16.);
    let inset = px(2.);
    let travel = bg_width - thumb_size - inset * 2.0;
    let thumb_x = travel * progress;

    BaseSwitch::new(id.clone())
        .checked(checked)
        .disabled(disabled)
        .accessibility_label(accessibility_label)
        .when(!disabled, |this| this.cursor_pointer())
        .when(disabled, |this| this.cursor_not_allowed())
        .when_some(on_change, |this, on_change| {
            this.on_change(move |next, _, window, cx| on_change(next, window, cx))
        })
        .child(
            SwitchTrack::new((id, "track"))
                .checked(checked)
                .disabled(disabled)
                .w(bg_width)
                .h(bg_height)
                .flex()
                .items_center()
                .flex_shrink_0()
                .rounded(bg_height)
                .p(inset)
                .bg(track_bg)
                .child(
                    SwitchThumb::new(checked)
                        .rounded(bg_height)
                        .size(thumb_size)
                        .ml(thumb_x)
                        .bg(thumb_bg),
                ),
        )
        .into_any_element()
}

fn register_wide_toggle_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    tooltip: impl Into<SharedString>,
    active: bool,
    cx: &App,
) -> Button {
    let theme = cx.theme();
    let tooltip = tooltip.into();
    let (bg, hover_bg, active_bg, fg, hover_fg, border) = if active {
        (
            theme.button_primary,
            theme.button_primary_hover,
            theme.button_primary_active,
            theme.button_primary_foreground,
            theme.button_primary_foreground,
            theme.button_primary,
        )
    } else {
        (
            theme.muted,
            theme.accent,
            theme.muted.blend(theme.foreground.alpha(0.14)),
            theme.foreground.alpha(0.85),
            theme.foreground,
            theme.border,
        )
    };

    // Match the old Compose RegisterRow toggle buttons (70dp x 45dp ≈ 1.56:1)
    // at the exact same `h_8()` height as the adjacent Read / Write buttons.
    Button::new(id)
        .selected(active)
        .toggled(active)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(bg)
                .foreground(fg)
                .hover(hover_bg)
                .hover_foreground(hover_fg)
                .active(active_bg),
        )
        .rounded(ButtonRounded::Medium)
        .border_1()
        .border_color(border)
        .flex_shrink_0()
        .w(rems(2.0 * 70.0 / 45.0))
        .h_8()
        .p_0()
        .child(icon.into().size_6())
        .accessibility_label(tooltip.clone())
        .tooltip(tooltip)
}

fn radix_selector(
    id_prefix: String,
    active_radix: Radix,
    window: &mut Window,
    cx: &mut App,
    on_select: impl Fn(Radix, &mut Window, &mut App) + Clone + 'static,
) -> Div {
    let title_color = cx.theme().foreground;
    let options = Radix::ALL
        .into_iter()
        .map(|radix| MultiSliderOption {
            value: radix,
            label: radix.prefix().into(),
            tooltip: Some(radix.name().into()),
            id: ElementId::Name(format!("{id_prefix}-radix-{}", radix.prefix()).into()),
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_semibold()
                .text_color(title_color)
                .child("Radix"),
        )
        .child(multi_slider(
            format!("{id_prefix}-radix-slider"),
            options,
            active_radix,
            px(124.),
            window,
            cx,
            on_select,
        ))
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
        .flex_none()
        .gap_0p5()
        .w(width)
        .child(
            div()
                .text_sm()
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

impl RegisterInterfacePanel {
    #[allow(clippy::too_many_arguments)]
    fn render_register_row(
        &self,
        snapshot: RowRenderSnapshot,
        connected: bool,
        show_labels: bool,
        show_config: bool,
        is_overlay: bool,
        theme: &gpui_kit::component::Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let RowRenderSnapshot {
            address,
            label: row_label,
            label_input,
            value_input,
            frac_bits_input,
            raw_value,
            radix: row_radix,
            signed: row_signed,
            frac_bits: row_frac_bits,
            valid: row_valid,
            frac_valid,
            running,
            watching,
            show_graph,
            show_bits,
            graph_data,
            graph_interaction,
        } = snapshot;

        let panel_weak = cx.entity().downgrade();
        let id_prefix = if is_overlay {
            format!("overlay-register-row-{address}")
        } else {
            format!("register-row-{address}")
        };

        let mut value_input_view = Input::new(&value_input).disabled(running || is_overlay);
        if row_radix != Radix::Decimal {
            value_input_view = value_input_view.prefix(
                div()
                    .text_sm()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(row_radix.prefix()),
            );
        }

        let label_slot = if is_overlay {
            show_labels.then(|| {
                div()
                    .flex_none()
                    .pl_3()
                    .child(labeled_field(
                        "Label",
                        px(150.),
                        false,
                        Input::new(&label_input).disabled(true),
                        cx,
                    ))
                    .into_any_element()
            })
        } else {
            animated_visibility(
                ("register-row-label-visibility", address as usize),
                show_labels,
                VisibilityTransition::expand_horizontally(),
                window,
                cx,
                |_, cx| {
                    div().flex_none().pl_3().child(labeled_field(
                        "Label",
                        px(150.),
                        false,
                        Input::new(&label_input),
                        cx,
                    ))
                },
            )
        };

        let config_slot = if is_overlay {
            show_config.then(|| {
                let muted = cx.theme().muted_foreground;
                div()
                    .flex_none()
                    .pl_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(radix_selector(
                        id_prefix.clone(),
                        row_radix,
                        window,
                        cx,
                        |_, _, _| {},
                    ))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_sm()
                                    .whitespace_nowrap()
                                    .text_color(muted)
                                    .child("Signed:"),
                            )
                            .child(signed_switch(
                                ("overlay-register-signed", address as usize),
                                row_signed,
                                true,
                                format!("Signed for address {address}"),
                                window,
                                cx,
                                None,
                            )),
                    )
                    .child(labeled_field(
                        "Fractional Bits",
                        px(108.),
                        !frac_valid,
                        Input::new(&frac_bits_input).disabled(true),
                        cx,
                    ))
                    .into_any_element()
            })
        } else {
            animated_visibility(
                ("register-row-config-visibility", address as usize),
                show_config,
                VisibilityTransition::expand_horizontally(),
                window,
                cx,
                |window, cx| {
                    let muted = cx.theme().muted_foreground;
                    div()
                        .flex_none()
                        .pl_3()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(radix_selector(id_prefix.clone(), row_radix, window, cx, {
                            let view = panel_weak.clone();
                            move |radix, _, cx| {
                                let _ = view.update(cx, |panel, cx| {
                                    panel.set_row_radix(address, radix, cx);
                                });
                            }
                        }))
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .whitespace_nowrap()
                                        .text_color(muted)
                                        .child("Signed:"),
                                )
                                .child(signed_switch(
                                    ("register-signed", address as usize),
                                    row_signed,
                                    false,
                                    format!("Signed for address {address}"),
                                    window,
                                    cx,
                                    Some({
                                        let view = panel_weak.clone();
                                        Rc::new(move |checked, _, cx| {
                                            let _ = view.update(cx, |panel, cx| {
                                                panel.set_row_signed(address, checked, cx);
                                            });
                                        })
                                    }),
                                )),
                        )
                        .child(labeled_field(
                            "Fractional Bits",
                            px(108.),
                            !frac_valid,
                            Input::new(&frac_bits_input),
                            cx,
                        ))
                },
            )
        };

        let bitfield_slot = if is_overlay {
            show_bits
                .then(|| render_bitfield_strip(address, raw_value, true, true, cx, |_, _, _| {}))
        } else {
            let view = panel_weak.clone();
            animated_visibility(
                ("register-row-bits-visibility", address as usize),
                show_bits,
                VisibilityTransition::expand_vertically(),
                window,
                cx,
                move |_, cx| {
                    let view = view.clone();
                    render_bitfield_strip(
                        address,
                        raw_value,
                        running,
                        false,
                        cx,
                        move |bit, _, cx| {
                            let _ = view.update(cx, |panel, cx| {
                                panel.toggle_register_bit(address, bit, cx);
                            });
                        },
                    )
                },
            )
        };

        let graph_link = self.graph_link.clone();
        let graph_border = theme.border;
        let graph_header_bg = theme.muted.alpha(0.32);
        let graph_header_fg = theme.muted_foreground;
        let graph_header_font = theme.mono_font_family.clone();
        let sample_count = graph_data.borrow().points().len();
        let graph_title = {
            let samples_text = if sample_count == 1 {
                "1 sample".to_owned()
            } else {
                format!("{sample_count} samples")
            };
            let trimmed_label = row_label.trim();
            if trimmed_label.is_empty() {
                format!("Address {address} (0x{address:08X}) · {samples_text}")
            } else {
                format!("{trimmed_label} · 0x{address:08X} ({samples_text})")
            }
        };
        let on_graph_change: Rc<dyn Fn(&mut App)> = {
            let view = panel_weak.clone();
            Rc::new(move |cx| {
                let _ = view.update(cx, |_, cx| cx.notify());
            })
        };
        let graph_total_height = GRAPH_HEIGHT_PX + GRAPH_HEADER_HEIGHT_PX;
        let graph_slot = if is_overlay {
            show_graph.then(|| {
                div()
                    .w_full()
                    .h(px(graph_total_height))
                    .pr_3()
                    .pb_2p5()
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .rounded_sm()
                            .overflow_hidden()
                            .border_1()
                            .border_color(graph_border)
                            .child(
                                div()
                                    .h(px(GRAPH_HEADER_HEIGHT_PX))
                                    .flex_none()
                                    .px_2()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .bg(graph_header_bg)
                                    .border_b_1()
                                    .border_color(graph_border)
                                    .child(
                                        div()
                                            .font_family(graph_header_font.clone())
                                            .text_xs()
                                            .text_color(graph_header_fg)
                                            .child(graph_title.clone()),
                                    )
                                    .child(
                                        Button::new((
                                            "overlay-register-graph-export-csv",
                                            address as usize,
                                        ))
                                        .xsmall()
                                        .outline()
                                        .icon(Icon::default().path("alchitry/icons/download.svg"))
                                        .label("Export CSV")
                                        .disabled(true),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(RealtimeGraphCanvas {
                                        id: ElementId::Name(
                                            format!("overlay-register-graph-canvas-{address}")
                                                .into(),
                                        ),
                                        address,
                                        data: graph_data,
                                        link: graph_link,
                                        interaction: graph_interaction,
                                        radix: row_radix,
                                        signed: row_signed,
                                        fractional_bits: row_frac_bits,
                                        on_change: on_graph_change,
                                    }),
                            ),
                    )
                    .into_any_element()
            })
        } else {
            let export_view = panel_weak.clone();
            animated_visibility(
                ("register-row-graph-visibility", address as usize),
                show_graph,
                VisibilityTransition::expand_vertically(),
                window,
                cx,
                move |_, _| {
                    let export_view = export_view.clone();
                    div()
                        .id(("register-graph-container", address as usize))
                        .test_support()
                        .w_full()
                        .h(px(graph_total_height))
                        .pr_3()
                        .pb_2p5()
                        .child(
                            div()
                                .size_full()
                                .flex()
                                .flex_col()
                                .rounded_sm()
                                .overflow_hidden()
                                .border_1()
                                .border_color(graph_border)
                                .child(
                                    div()
                                        .h(px(GRAPH_HEADER_HEIGHT_PX))
                                        .flex_none()
                                        .px_2()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .bg(graph_header_bg)
                                        .border_b_1()
                                        .border_color(graph_border)
                                        .child(
                                            div()
                                                .font_family(graph_header_font.clone())
                                                .text_xs()
                                                .text_color(graph_header_fg)
                                                .child(graph_title.clone()),
                                        )
                                        .child(
                                            Button::new((
                                                "register-graph-export-csv",
                                                address as usize,
                                            ))
                                            .xsmall()
                                            .outline()
                                            .icon(
                                                Icon::default().path("alchitry/icons/download.svg"),
                                            )
                                            .label("Export CSV")
                                            .tooltip("Export captured graph samples to CSV")
                                            .disabled(sample_count == 0)
                                            .on_click(move |_, window, cx| {
                                                let _ = export_view.update(cx, |panel, cx| {
                                                    panel
                                                        .prompt_export_row_csv(address, window, cx);
                                                });
                                            }),
                                        ),
                                )
                                .child(div().flex_1().min_h_0().w_full().child(
                                    RealtimeGraphCanvas {
                                        id: ElementId::Name(
                                            format!("register-graph-canvas-{address}").into(),
                                        ),
                                        address,
                                        data: graph_data,
                                        link: graph_link,
                                        interaction: graph_interaction,
                                        radix: row_radix,
                                        signed: row_signed,
                                        fractional_bits: row_frac_bits,
                                        on_change: on_graph_change,
                                    },
                                )),
                        )
                },
            )
        };

        let drag_handle = div()
            .id((
                if is_overlay {
                    "overlay-register-drag-handle"
                } else {
                    "register-drag-handle"
                },
                address as usize,
            ))
            .test_support()
            .w(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .when(is_overlay, |this| this.cursor_grabbing())
            .when(!is_overlay, |this| {
                this.cursor_grab()
                    .hover(|this| this.text_color(theme.foreground))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, event: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            panel.start_drag(address, event.position.y, cx);
                        }),
                    )
            })
            .text_color(theme.muted_foreground.alpha(0.75))
            .child(
                Icon::default()
                    .path("alchitry/icons/drag_indicator.svg")
                    .size_4(),
            );

        let read_btn = Button::new((
            if is_overlay {
                "overlay-register-read"
            } else {
                "register-read"
            },
            address as usize,
        ))
        .label("Read")
        .outline()
        .disabled(!connected || running || is_overlay)
        .when(!is_overlay, |btn| {
            btn.on_click(cx.listener(move |panel, _, _, cx| {
                panel.trigger_read(address, cx);
            }))
        });

        let write_btn = Button::new((
            if is_overlay {
                "overlay-register-write"
            } else {
                "register-write"
            },
            address as usize,
        ))
        .label("Write")
        .outline()
        .disabled(!connected || running || !row_valid || is_overlay)
        .when(!is_overlay, |btn| {
            btn.on_click(cx.listener(move |panel, _, _, cx| {
                panel.trigger_write(address, cx);
            }))
        });

        let watch_btn = register_wide_toggle_button(
            (
                if is_overlay {
                    "overlay-register-watch"
                } else {
                    "register-watch"
                },
                address as usize,
            ),
            Icon::default().path("alchitry/icons/glasses.svg"),
            "Watch Register",
            watching,
            cx,
        )
        .disabled((running && !watching) || is_overlay)
        .when(!is_overlay, |btn| {
            btn.on_click(cx.listener(move |panel, _, _, cx| {
                panel.toggle_watch(address, cx);
            }))
        });

        let graph_btn = register_wide_toggle_button(
            (
                if is_overlay {
                    "overlay-register-graph"
                } else {
                    "register-graph"
                },
                address as usize,
            ),
            Icon::default().path("alchitry/icons/chart.svg"),
            "Show Graph",
            show_graph,
            cx,
        )
        .disabled(is_overlay)
        .when(!is_overlay, |btn| {
            btn.on_click(cx.listener(move |panel, _, _, cx| {
                panel.toggle_graph(address, cx);
            }))
        });

        let bits_btn = register_wide_toggle_button(
            (
                if is_overlay {
                    "overlay-register-bits"
                } else {
                    "register-bits"
                },
                address as usize,
            ),
            Icon::default().path("alchitry/icons/bits.svg"),
            "Show Bitfield",
            show_bits,
            cx,
        )
        .disabled(is_overlay)
        .when(!is_overlay, |btn| {
            btn.on_click(cx.listener(move |panel, _, _, cx| {
                panel.toggle_bits(address, cx);
            }))
        });

        let remove_btn = toggle_icon_button(
            (
                if is_overlay {
                    "overlay-register-remove"
                } else {
                    "register-remove"
                },
                address as usize,
            ),
            Icon::default().path("alchitry/icons/close.svg"),
            "Remove Register",
            false,
            cx,
        )
        .disabled(is_overlay)
        .when(!is_overlay, |btn| {
            btn.on_click(cx.listener(move |panel, _, _, cx| {
                panel.remove_register(address, cx);
            }))
        });

        let row_bounds_map = self.drag_bounds.rows.clone();
        div()
            .id((
                if is_overlay {
                    "overlay-register-row"
                } else {
                    "register-row"
                },
                address as usize,
            ))
            .test_support()
            .relative()
            .w_full()
            .flex()
            .flex_row()
            .border_b_1()
            .border_color(theme.border)
            .bg(if is_overlay {
                theme.tab_active
            } else {
                theme.muted.alpha(0.14)
            })
            .when(!is_overlay, |this| {
                this.child(BoundsObserver::new(move |bounds| {
                    row_bounds_map.borrow_mut().insert(address, bounds);
                }))
            })
            .child(drag_handle)
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id((
                                if is_overlay {
                                    "overlay-register-row-controls"
                                } else {
                                    "register-row-controls"
                                },
                                address as usize,
                            ))
                            .test_support()
                            .flex()
                            .flex_row()
                            .items_center()
                            .py_2p5()
                            .pr_3()
                            .child(
                                div()
                                    .id((
                                        if is_overlay {
                                            "overlay-register-row-address"
                                        } else {
                                            "register-row-address"
                                        },
                                        address as usize,
                                    ))
                                    .test_support()
                                    .w(px(195.))
                                    .flex_none()
                                    .flex()
                                    .items_baseline()
                                    .gap_1p5()
                                    .whitespace_nowrap()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_sm()
                                    .child(
                                        div().font_semibold().child(format!("Address: {address}")),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(theme.muted_foreground)
                                            .child(format!("0x{address:08X}")),
                                    ),
                            )
                            .children(label_slot)
                            .children(config_slot)
                            .child(div().flex_none().pl_3().child(labeled_field(
                                "Value",
                                px(160.),
                                !row_valid,
                                value_input_view,
                                cx,
                            )))
                            .child(
                                div()
                                    .flex_none()
                                    .pl_3()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(read_btn)
                                    .child(write_btn)
                                    .child(watch_btn)
                                    .child(graph_btn)
                                    .child(bits_btn),
                            )
                            .child(div().flex_1().min_w(px(12.)))
                            .child(remove_btn),
                    )
                    .children(bitfield_slot)
                    .children(graph_slot),
            )
            .into_any_element()
    }

    fn render_drop_slot(
        &self,
        slot_index: usize,
        height_px: f32,
        alpha: f32,
        theme: &gpui_kit::component::Theme,
    ) -> AnyElement {
        let slots = self.drag_bounds.slots.clone();
        let display_h = height_px.max(1.0);
        div()
            .id(("register-drop-slot", slot_index))
            .test_support()
            .aria_label(format!("drop-slot:{height_px:.1}:{alpha:.2}"))
            .relative()
            .w_full()
            .h(px(display_h))
            .overflow_hidden()
            .child(BoundsObserver::new(move |bounds| {
                let mut guard = slots.borrow_mut();
                if guard.len() <= slot_index {
                    guard.resize(slot_index + 1, None);
                }
                guard[slot_index] = Some(bounds);
            }))
            .when(alpha > 0.005, |this| {
                this.bg(theme.foreground.alpha(0.10 * alpha))
                    .border_y_1()
                    .border_color(theme.primary.alpha(0.45 * alpha))
            })
            .into_any_element()
    }
}

impl Render for RegisterInterfacePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.synchronize_inputs(window, cx);
        self.advance_drag_settle(window, cx);
        let theme = cx.theme().clone();
        let connected = self.connection.is_some();
        let devices = self.devices.clone();
        let selected = self.selected_device;
        let panel_entity = cx.entity();
        let device_label = selected
            .map(|(board, index)| format!("{} · {}", board.name(), index + 1))
            .unwrap_or_else(|| "No device".to_owned());

        let can_add = self.can_add_address();
        let duplicate_address = self.address_state.valid && !can_add;
        let addr_value = self.address_state.value as u32;
        let any_watching = self.rows.iter().any(|row| row.watching);
        let any_graph_samples = self.has_any_graph_samples();
        let rows_empty = self.rows.is_empty();
        let collecting = self.collecting_values;
        let show_labels = self.show_labels;
        let show_config = self.show_config;
        let auto_reconnect_on_load = self.auto_reconnect_on_load;
        let address_radix = self.address_state.radix;

        let address_input_view = {
            let mut input = Input::new(&self.address_input);
            if address_radix != Radix::Decimal {
                input = input.prefix(
                    div()
                        .text_sm()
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
            .flex_shrink_0()
            .disabled(!can_add)
            .on_click(cx.listener(|panel, _, window, cx| {
                panel.add_current_address(window, cx);
            }));
        if duplicate_address {
            add_btn = add_btn.tooltip(format!("Address \"{addr_value}\" is already in use."));
        }

        let map_menu_entity = panel_entity.clone();
        let map_menu_btn = Button::new("register-map-menu")
            .label("Map")
            .outline()
            .flex_shrink_0()
            .tooltip("Save, load, export, or clear register maps")
            .dropdown_menu(move |menu, window, _cx| {
                let save_view = map_menu_entity.clone();
                let load_view = map_menu_entity.clone();
                let export_view = map_menu_entity.clone();
                let clear_view = map_menu_entity.clone();
                menu.item(
                    PopupMenuItem::new("Save Map As…").on_click(window.listener_for(
                        &save_view,
                        |panel, _, window, cx| {
                            panel.prompt_save_map_as(window, cx);
                        },
                    )),
                )
                .item(
                    PopupMenuItem::new("Load Map…").on_click(window.listener_for(
                        &load_view,
                        |panel, _, window, cx| {
                            panel.prompt_load_map(window, cx);
                        },
                    )),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Export All Graphs CSV…")
                        .disabled(!any_graph_samples)
                        .on_click(window.listener_for(&export_view, |panel, _, window, cx| {
                            panel.prompt_export_all_graphs_csv(window, cx);
                        })),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Clear All Registers")
                        .disabled(rows_empty)
                        .on_click(window.listener_for(&clear_view, |panel, _, _, cx| {
                            panel.clear_all_registers(cx);
                        })),
                )
            });

        let watch_toolbar_controls = animated_visibility(
            "register-toolbar-watch-visibility",
            any_watching,
            VisibilityTransition::expand_horizontally(),
            window,
            cx,
            |_, cx| {
                div()
                    .pl_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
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
            },
        );

        let address_radix_view = cx.entity().downgrade();
        let address_radix_slider = radix_selector(
            "register-address".to_owned(),
            address_radix,
            window,
            cx,
            move |radix, _, cx| {
                let _ =
                    address_radix_view.update(cx, |panel, cx| panel.set_address_radix(radix, cx));
            },
        );

        let toolbar_content = div()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .items_end()
            .gap_3()
            .px_3()
            .py_2()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .whitespace_nowrap()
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
                    .flex_shrink_0()
                    .toggled(connected)
                    .disabled(!connected && selected.is_none())
                    .icon(Icon::default().path(if connected {
                        "alchitry/icons/link-off.svg"
                    } else {
                        "alchitry/icons/link.svg"
                    }))
                    .tooltip(if connected { "Disconnect" } else { "Connect" })
                    .accessibility_label(if connected { "Disconnect" } else { "Connect" })
                    .when(connected, |button| {
                        button
                            .primary()
                            .on_click(cx.listener(|panel, _, _, cx| panel.disconnect(cx)))
                    })
                    .when(!connected, |button| {
                        button
                            .outline()
                            .on_click(cx.listener(|panel, _, _, cx| panel.connect(cx)))
                    }),
            )
            .child(
                toggle_button(
                    "register-auto-reconnect-toggle",
                    "Reconnect on load",
                    auto_reconnect_on_load,
                )
                .flex_shrink_0()
                .tooltip(
                    "Automatically pause register interface connection during FPGA load and reconnect afterward",
                )
                .on_click(cx.listener(|panel, _, _, cx| panel.toggle_auto_reconnect(cx))),
            )
            .child(address_radix_slider)
            .child(labeled_field(
                "Address",
                px(136.),
                !self.address_state.valid,
                address_input_view,
                cx,
            ))
            .child(add_btn)
            .child(map_menu_btn)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                toggle_icon_button(
                                    "register-toggle-labels",
                                    Icon::default().path("alchitry/icons/label.svg"),
                                    "Show Labels",
                                    show_labels,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |panel, _, _, cx| {
                                        panel.toggle_labels(cx);
                                    },
                                )),
                            )
                            .child(
                                toggle_icon_button(
                                    "register-toggle-config",
                                    Icon::default().path("alchitry/icons/gear.svg"),
                                    "Show Configuration",
                                    show_config,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |panel, _, _, cx| {
                                        panel.toggle_config(cx);
                                    },
                                )),
                            )
                            .when(any_graph_samples, |this| {
                                this.child(
                                    toggle_icon_button(
                                        "register-export-all-csv",
                                        Icon::default().path("alchitry/icons/download.svg"),
                                        "Export All Graphs CSV",
                                        false,
                                        cx,
                                    )
                                    .on_click(cx.listener(
                                        |panel, _, window, cx| {
                                            panel.prompt_export_all_graphs_csv(window, cx);
                                        },
                                    )),
                                )
                            }),
                    )
                    .children(watch_toolbar_controls),
            )
            .child(
                div()
                    .id("register-interface-status")
                    .test_support()
                    .flex_1()
                    .min_w(px(120.))
                    .whitespace_nowrap()
                    .text_right()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(self.status.clone()),
            );

        let toolbar = div()
            .relative()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .bg(theme.tab_active)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("register-toolbar-scroll")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(toolbar_content)
                    .smooth_scroll(&self.toolbar_scroll)
                    .map_vertical_wheel_to_horizontal(),
            )
            .horizontal_scrollbar(self.toolbar_scroll.scroll_handle());

        let now = cx.background_executor().now();
        let row_snapshots = self
            .rows
            .iter()
            .map(|row| RowRenderSnapshot {
                address: row.address,
                label: row.label.clone(),
                label_input: row.label_input.clone(),
                value_input: row.value_input.clone(),
                frac_bits_input: row.frac_bits_input.clone(),
                raw_value: row.value_state.value,
                radix: row.value_state.radix,
                signed: row.value_state.signed,
                frac_bits: row.value_state.fractional_bits,
                valid: row.value_state.valid,
                frac_valid: row.frac_bits_valid,
                running: row.running,
                watching: row.watching,
                show_graph: row.show_graph,
                show_bits: row.show_bits,
                graph_data: row.graph_data.clone(),
                graph_interaction: row.graph_interaction.clone(),
            })
            .collect::<Vec<_>>();

        let drag_snapshot = self.drag.clone();
        let mut list_items: Vec<AnyElement> = Vec::new();
        let mut dragged_overlay_snapshot: Option<RowRenderSnapshot> = None;

        if let Some(drag) = &drag_snapshot {
            let slot_h = |slot: usize| {
                drag.slot_heights
                    .get(slot)
                    .map(|t| t.value(now) * drag.dragged_height)
                    .unwrap_or(0.0)
            };
            let slot_a = |slot: usize| {
                drag.slot_alphas
                    .get(slot)
                    .map(|t| t.value(now))
                    .unwrap_or(0.0)
            };

            list_items.push(self.render_drop_slot(0, slot_h(0), slot_a(0), &theme));
            let mut slot_cursor = 1usize;

            for snapshot in row_snapshots {
                if snapshot.address == drag.key {
                    let collapse_h = drag.orig_collapse.value(now) * drag.dragged_height;
                    let row_bounds_map = self.drag_bounds.rows.clone();
                    let address = snapshot.address;
                    list_items.push(
                        div()
                            .id(("register-drag-source-spacer", address as usize))
                            .test_support()
                            .aria_label(format!("drag-source-spacer:{collapse_h:.1}"))
                            .relative()
                            .w_full()
                            .h(px(collapse_h))
                            .overflow_hidden()
                            .child(BoundsObserver::new(move |bounds| {
                                row_bounds_map.borrow_mut().insert(address, bounds);
                            }))
                            .into_any_element(),
                    );
                    dragged_overlay_snapshot = Some(snapshot);
                } else {
                    list_items.push(self.render_register_row(
                        snapshot,
                        connected,
                        show_labels,
                        show_config,
                        false,
                        &theme,
                        window,
                        cx,
                    ));
                    list_items.push(self.render_drop_slot(
                        slot_cursor,
                        slot_h(slot_cursor),
                        slot_a(slot_cursor),
                        &theme,
                    ));
                    slot_cursor += 1;
                }
            }
        } else {
            for snapshot in row_snapshots {
                list_items.push(self.render_register_row(
                    snapshot,
                    connected,
                    show_labels,
                    show_config,
                    false,
                    &theme,
                    window,
                    cx,
                ));
            }
        }

        let overlay_element =
            if let (Some(drag), Some(snapshot)) = (&drag_snapshot, dragged_overlay_snapshot) {
                let viewport_bounds = self.drag_bounds.viewport.get();
                let slots = self.drag_bounds.slots.borrow();
                let orig_bounds = self.drag_bounds.rows.borrow().get(&drag.key).copied();
                let overlay_y = drag.overlay_y(viewport_bounds, &slots, orig_bounds, now);
                let overlay_alpha = drag.overlay_alpha(now);
                drop(slots);
                let content = self.render_register_row(
                    snapshot,
                    connected,
                    show_labels,
                    show_config,
                    true,
                    &theme,
                    window,
                    cx,
                );
                let scroll_x = self.scroll.scroll_handle().offset().x;
                Some(
                    div()
                        .id("register-drag-overlay")
                        .test_support()
                        .aria_label(format!("drag-overlay:{overlay_y:.1}:{overlay_alpha:.2}"))
                        .absolute()
                        .top(px(overlay_y))
                        .left(scroll_x)
                        .w(px(drag.dragged_width))
                        .opacity(overlay_alpha)
                        .shadow_md()
                        .border_1()
                        .border_color(theme.border)
                        .child(content),
                )
            } else {
                None
            };

        let drag_listener = drag_snapshot
            .as_ref()
            .is_some_and(ActiveReorderDrag::is_dragging)
            .then(|| {
                let view_move = cx.entity().downgrade();
                let view_up = cx.entity().downgrade();
                DragSessionListener::new(
                    move |pointer_y, _, cx| {
                        let _ = view_move.update(cx, |panel, cx| {
                            panel.update_drag_pointer(pointer_y, cx);
                        });
                    },
                    move |_, cx| {
                        let _ = view_up.update(cx, |panel, cx| {
                            panel.finish_drag(false, cx);
                        });
                    },
                )
            });

        let viewport_cell = self.drag_bounds.viewport.clone();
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
                .child(BoundsObserver::new(move |bounds| {
                    viewport_cell.set(bounds);
                }))
                .child(
                    div()
                        .id("register-rows-scroll")
                        .size_full()
                        .flex()
                        .flex_row()
                        .items_start()
                        .overflow_scroll()
                        .child(
                            div()
                                .flex_none()
                                .min_w_full()
                                .flex()
                                .flex_col()
                                .children(list_items),
                        )
                        .smooth_scroll(&self.scroll),
                )
                .children(overlay_element)
                .children(drag_listener)
                .scrollbar(self.scroll.scroll_handle(), ScrollbarAxis::Both)
                .into_any_element()
        };

        div()
            .id("register-interface-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    panel.finish_drag(true, cx);
                }
            }))
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(toolbar)
            .child(body)
    }
}
