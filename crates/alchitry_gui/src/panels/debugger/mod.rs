//! Hardware Debugger dock panel for configuring probes (`debug.json`),
//! triggers, live RAM depth reclamation, and streaming/triggered captures on
//! connected Alchitry boards.

pub(crate) mod state;
pub(crate) mod worker;

#[cfg(not(test))]
use std::time::Duration;
use std::{
    cell::Cell,
    collections::HashSet,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::load_debug_manifest;
use alchitry_interface::debugger::{
    CaptureState, CoreStatus, DEFAULT_DEBUG_TCK_HZ, DEFAULT_DEBUG_UART_BAUD, DebugProfile,
    TriggerRule,
};
use alchitry_project::{
    DebugConfig, DebugProbeDomain, DebugProbeSignal, DebugProfileChoice, DebugTransportChoice,
    DesignHierarchy, HierarchyNode, Language,
};
use alchitry_waveform::ValueRadix;
use gpui_kit::{
    base::{StyledExt as _, TestSupportExt as _},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

pub(crate) use state::HardwareDebuggerState;
use worker::{
    ArmCaptureRequest, DebuggerCommand, DebuggerEvent, DebuggerTransportMode, debugger_worker,
};

use crate::{
    services::board_connections::{BoardConnections, BoardSnapshot},
    ui::{
        BoardConnectionControls, BoardConnectionState, LabsButtonExt, LabsCheckbox as Checkbox,
        MultiSlider, MultiSliderOption, SerialBoardConnectionControls, SmoothScrollExt,
        SmoothScrollHandle, fading_tab_close_button, ghost_button, icon_button,
        multi_slider_compact, primary_button, secondary_button, tab_close_button, text_input,
        toggle_button,
    },
    workspace::{SharedWorkspace, WorkspaceShell, actions::BuildProject},
};

const RAM_DEPTH_PRESETS: &[u32] = &[256, 512, 1024, 2048, 4096];
const PRE_TRIGGER_PRESETS: &[u8] = &[0, 25, 50, 75, 90];
const MAX_HIERARCHY_DEPTH: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DebuggerViewTab {
    LiveCapture,
    ProbeSetup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveTransportChoice {
    Jtag,
    Uart,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SignalTreeLeaf {
    local_name: String,
    full_path: String,
    kind_label: &'static str,
    width_hint: Option<String>,
}

#[derive(Clone, Debug)]
struct SignalTreeNode {
    node_id: String,
    instance_label: String,
    module_name: String,
    signals: Vec<SignalTreeLeaf>,
    children: Vec<SignalTreeNode>,
}

struct ActiveDebuggerConnection {
    board: Board,
    device_index: usize,
    transport: ActiveTransportChoice,
    baud: u32,
    stop: Arc<AtomicBool>,
    commands: async_channel::Sender<DebuggerCommand>,
}

struct PausedForLoad {
    board: Board,
    device_index: usize,
    transport: ActiveTransportChoice,
    baud: u32,
}

pub(crate) struct HardwareDebuggerPanel {
    pub(crate) shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    active_in_group: bool,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    focus_handle: FocusHandle,

    pub(crate) state: HardwareDebuggerState,
    active_tab: DebuggerViewTab,

    // Probe Setup (`debug.json`) state
    pub(crate) config: DebugConfig,
    config_feedback: Option<String>,
    clock_input: Entity<InputState>,
    freq_mhz_input: Entity<InputState>,
    custom_signal_input: Entity<InputState>,
    signal_filter_input: Entity<InputState>,
    signal_filter: String,
    cached_hierarchy_rev: u64,
    cached_signal_tree: Option<SignalTreeNode>,
    expanded_tree_nodes: HashSet<String>,

    // Live hardware connection state
    #[cfg_attr(test, allow(dead_code))]
    window_handle: AnyWindowHandle,
    board_connections: Entity<BoardConnections>,
    board_connection: BoardConnectionState,
    selected_transport: ActiveTransportChoice,
    baud_input: Entity<InputState>,
    connection: Option<ActiveDebuggerConnection>,
    auto_reconnect_on_load: bool,
    paused_for_load: Option<PausedForLoad>,
    live_status: Option<CoreStatus>,
    capture_seq: u64,

    // Scroll handles
    toolbar_scroll: SmoothScrollHandle,
    body_scroll: SmoothScrollHandle,

    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PanelEvent> for HardwareDebuggerPanel {}

impl Focusable for HardwareDebuggerPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for HardwareDebuggerPanel {
    fn panel_name(&self) -> &'static str {
        "HardwareDebuggerPanel"
    }

    fn closable(&self, _cx: &App) -> bool {
        false
    }

    fn zoomable(&self, _cx: &App) -> bool {
        false
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_in_group != active {
            self.active_in_group = active;
            self.notify_tab_group(cx);
        }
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

impl Panel for HardwareDebuggerPanel {
    fn title(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity_id = cx.entity_id();
        let close_visible = self.active_in_group || self.title_hovered.get();
        let shell = self.shell.clone();
        let connected = self.state.connected_info.is_some();
        let success_color = cx.theme().success;

        div()
            .id("hardware-debugger-tab-title")
            .test_support()
            .flex()
            .items_center()
            .gap(rems(0.45))
            .when(connected, |el| {
                el.child(div().size(px(7.)).rounded_full().bg(success_color))
            })
            .child(div().child("Hardware Debugger"))
            .child(fading_tab_close_button(
                ("hardware-debugger-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-hardware-debugger-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_hardware_debugger(entity_id, window, cx);
                            });
                        });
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

impl Drop for HardwareDebuggerPanel {
    fn drop(&mut self) {
        if let Some(conn) = self.connection.take() {
            conn.stop.store(true, Ordering::Relaxed);
        }
    }
}

impl HardwareDebuggerPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let clock_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("clk");
            state.set_value("clk", window, cx);
            state
        });
        let freq_mhz_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("100");
            state.set_value("100", window, cx);
            state
        });
        let custom_signal_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Add signal path (e.g. ctr.q, u_uart.rx_data)…")
        });
        let signal_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter project signals…"));
        let baud_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("1000000");
            state.set_value(DEFAULT_DEBUG_UART_BAUD.to_string(), window, cx);
            state
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &signal_filter_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.signal_filter = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &custom_signal_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_custom_signal_from_input(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &clock_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.sync_domain_metadata_from_inputs(cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &freq_mhz_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    this.sync_domain_metadata_from_inputs(cx);
                }
            },
        ));

        let board_connections = BoardConnections::global(cx);
        subscriptions.push(cx.observe(&board_connections, |panel, connections, cx| {
            let snapshot = connections.read(cx).snapshot().clone();
            panel.sync_connected_boards(&snapshot, cx);
        }));
        let initial_snapshot = board_connections.read(cx).snapshot().clone();

        let mut panel = Self {
            shared,
            shell,
            tab_group: None,
            active_in_group: true,
            title_hovered: Rc::new(Cell::new(false)),
            focus_handle: cx.focus_handle(),
            state: HardwareDebuggerState::default(),
            active_tab: DebuggerViewTab::ProbeSetup,
            config: DebugConfig::default(),
            config_feedback: None,
            clock_input,
            freq_mhz_input,
            custom_signal_input,
            signal_filter_input,
            signal_filter: String::new(),
            cached_hierarchy_rev: u64::MAX,
            cached_signal_tree: None,
            expanded_tree_nodes: HashSet::from([String::new()]),
            window_handle: window.window_handle(),
            board_connections,
            board_connection: BoardConnectionState::default(),
            selected_transport: ActiveTransportChoice::Jtag,
            baud_input,
            connection: None,
            auto_reconnect_on_load: true,
            paused_for_load: None,
            live_status: None,
            capture_seq: 0,
            toolbar_scroll: SmoothScrollHandle::default(),
            body_scroll: SmoothScrollHandle::default(),
            _subscriptions: subscriptions,
        };
        panel.reload_for_current_project(window, cx);
        panel.sync_connected_boards(&initial_snapshot, cx);
        panel
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    fn current_project_info(&self) -> Option<(PathBuf, Option<Board>)> {
        self.shared
            .session
            .borrow()
            .as_ref()
            .map(|session| (session.info.path.clone(), session.info.board))
    }

    fn current_build_dir(&self) -> Option<PathBuf> {
        let (alp_path, _) = self.current_project_info()?;
        Some(alp_path.parent()?.join("build"))
    }

    pub(crate) fn reload_for_current_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cached_hierarchy_rev = u64::MAX;
        self.cached_signal_tree = None;
        self.expanded_tree_nodes.clear();
        self.expanded_tree_nodes.insert(String::new());
        self.config_feedback = None;

        if let Some((alp_path, board)) = self.current_project_info() {
            match DebugConfig::try_load_sidecar(&alp_path) {
                Ok(Some(cfg)) => {
                    self.config = cfg;
                }
                Ok(None) => {
                    self.config = DebugConfig::default();
                }
                Err(err) => {
                    self.config = DebugConfig::default();
                    self.config_feedback = Some(err);
                }
            }

            // Pick default transport from project config or board family
            let resolved_transport = board
                .map(|b| self.config.transport.resolve_for_board(b))
                .unwrap_or(self.config.transport);
            self.selected_transport = match resolved_transport {
                DebugTransportChoice::Auto | DebugTransportChoice::Jtag => {
                    ActiveTransportChoice::Jtag
                }
                _ => ActiveTransportChoice::Uart,
            };

            let (clk, freq_mhz) = self
                .config
                .domains
                .first()
                .map(|d| {
                    let mhz = d.clock_freq_hz.unwrap_or(100_000_000) / 1_000_000;
                    (d.clock.clone(), mhz.max(1).to_string())
                })
                .unwrap_or_else(|| ("clk".to_owned(), "100".to_owned()));
            self.clock_input.update(cx, |input, cx| {
                input.set_value(clk, window, cx);
            });
            self.freq_mhz_input.update(cx, |input, cx| {
                input.set_value(freq_mhz, window, cx);
            });

            self.reload_manifest_from_build_dir();
            if self.state.manifest.is_some() || self.state.connected_info.is_some() {
                self.active_tab = DebuggerViewTab::LiveCapture;
            } else {
                self.active_tab = DebuggerViewTab::ProbeSetup;
            }
        } else {
            self.config = DebugConfig::default();
        }
        self.refresh_project_signal_tree();
        cx.notify();
    }

    pub(crate) fn on_build_finished(&mut self, cx: &mut Context<Self>) {
        self.reload_manifest_from_build_dir();
        if self.state.manifest.is_some() && self.config_feedback.is_some() {
            self.config_feedback = None;
        }
        cx.notify();
    }

    fn reload_manifest_from_build_dir(&mut self) {
        if let Some(build_dir) = self.current_build_dir()
            && let Ok(manifest) = load_debug_manifest(&build_dir)
        {
            self.state.load_manifest_preview(manifest);
        }
    }

    fn ensure_primary_domain(&mut self, cx: &App) -> &mut DebugProbeDomain {
        if self.config.domains.is_empty() {
            let clk = self.clock_input.read(cx).value().trim().to_owned();
            let clock = if clk.is_empty() {
                "clk".to_owned()
            } else {
                clk
            };
            let freq_hz = self
                .freq_mhz_input
                .read(cx)
                .value()
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|&v| v > 0)
                .map(|mhz| mhz.saturating_mul(1_000_000));
            self.config.domains.push(DebugProbeDomain {
                clock,
                reset: None,
                clock_freq_hz: freq_hz,
                signals: Vec::new(),
            });
        }
        &mut self.config.domains[0]
    }

    fn sync_domain_metadata_from_inputs(&mut self, cx: &mut Context<Self>) {
        let clk = self.clock_input.read(cx).value().trim().to_owned();
        let clock = if clk.is_empty() {
            "clk".to_owned()
        } else {
            clk
        };
        let freq_hz = self
            .freq_mhz_input
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .map(|mhz| mhz.saturating_mul(1_000_000));
        let domain = self.ensure_primary_domain(cx);
        if domain.clock != clock || domain.clock_freq_hz != freq_hz {
            domain.clock = clock;
            domain.clock_freq_hz = freq_hz;
            self.save_debug_config(cx);
        }
    }

    fn save_debug_config(&mut self, cx: &mut Context<Self>) {
        let Some((alp_path, _)) = self.current_project_info() else {
            self.config_feedback = Some("Open a project to save debug.json.".to_owned());
            cx.notify();
            return;
        };
        match self.config.save_sidecar(&alp_path) {
            Ok(_) => {
                self.config_feedback =
                    Some("Saved debug.json — rebuild and load bitstream to apply.".to_owned());
            }
            Err(err) => {
                self.config_feedback = Some(format!("Failed to save debug.json: {err}"));
            }
        }
        cx.notify();
    }

    fn add_probe_signal(&mut self, path: String, cx: &mut Context<Self>) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        let domain = self.ensure_primary_domain(cx);
        if domain.signals.iter().any(|s| s.path == trimmed) {
            return;
        }
        domain.signals.push(DebugProbeSignal {
            path: trimmed.to_owned(),
            width: None,
            radix: None,
        });
        if !self.config.enabled {
            self.config.enabled = true;
        }
        self.save_debug_config(cx);
    }

    fn remove_probe_signal(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(domain) = self.config.domains.first_mut()
            && index < domain.signals.len()
        {
            domain.signals.remove(index);
            self.save_debug_config(cx);
        }
    }

    fn set_probe_signal_selected(&mut self, path: &str, selected: bool, cx: &mut Context<Self>) {
        if selected {
            self.add_probe_signal(path.to_owned(), cx);
        } else if let Some(domain) = self.config.domains.first_mut() {
            let before = domain.signals.len();
            domain.signals.retain(|sig| sig.path != path);
            if domain.signals.len() != before {
                self.save_debug_config(cx);
            }
        }
    }

    fn toggle_tree_node_expanded(&mut self, node_id: &str, cx: &mut Context<Self>) {
        if !self.expanded_tree_nodes.remove(node_id) {
            self.expanded_tree_nodes.insert(node_id.to_owned());
        }
        cx.notify();
    }

    fn cycle_probe_config_radix(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(domain) = self.config.domains.first_mut()
            && let Some(sig) = domain.signals.get_mut(index)
        {
            sig.radix = match sig.radix.as_deref() {
                None | Some("hex") => Some("unsigned".to_owned()),
                Some("unsigned") => Some("signed".to_owned()),
                Some("signed") => Some("binary".to_owned()),
                Some("binary") => Some("ascii".to_owned()),
                _ => None,
            };
            self.save_debug_config(cx);
        }
    }

    fn add_custom_signal_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.custom_signal_input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.add_probe_signal(text, cx);
        self.custom_signal_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
    }

    fn refresh_project_signal_tree(&mut self) {
        let rev = self.shared.hierarchy_revision.get();
        if self.cached_hierarchy_rev == rev {
            return;
        }
        self.cached_hierarchy_rev = rev;
        self.cached_signal_tree = None;

        let hierarchy = self.shared.hierarchy.borrow();
        let Some(root) = hierarchy.root.as_ref() else {
            return;
        };
        let documents = self.shared.documents.borrow();
        self.cached_signal_tree = build_signal_tree(root, "", 0, &documents, &hierarchy);
    }

    fn sync_connected_boards(&mut self, snapshot: &BoardSnapshot, cx: &mut Context<Self>) {
        self.board_connection.apply_snapshot(snapshot);
        if self.connection.is_none() {
            if let Some(error) = &snapshot.last_error {
                self.state.status_message = format!("Device scan failed: {error}");
            } else if self.state.status_message.starts_with("Device scan failed:") {
                self.state.status_message = "Disconnected".to_owned();
            }
        }
        if let Some((board, _)) = self.board_connection.selected()
            && self.connection.is_none()
            && board.family() != FpgaFamily::Artix7
        {
            self.selected_transport = ActiveTransportChoice::Uart;
        }
        cx.notify();
    }

    fn parsed_baud(&self, cx: &App) -> u32 {
        self.baud_input
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|&b| b >= 9600)
            .unwrap_or(DEFAULT_DEBUG_UART_BAUD)
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection.is_some() {
            return;
        }
        let Some((board, device_index)) = self.board_connection.selected() else {
            self.state.status_message = "No board selected — connect an Alchitry board.".to_owned();
            cx.notify();
            return;
        };
        let transport = self.selected_transport;
        let baud = self.parsed_baud(cx);
        self.connect_with(board, device_index, transport, baud, window, cx);
    }

    fn connect_with(
        &mut self,
        board: Board,
        device_index: usize,
        transport: ActiveTransportChoice,
        baud: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_manifest_from_build_dir();
        let mode = match transport {
            ActiveTransportChoice::Jtag => DebuggerTransportMode::Jtag {
                tck_hz: DEFAULT_DEBUG_TCK_HZ as u32,
                chain: self
                    .state
                    .manifest
                    .as_ref()
                    .map_or(self.config.jtag_chain, |m| m.jtag_chain),
            },
            ActiveTransportChoice::Uart => DebuggerTransportMode::Uart { baud },
        };

        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let connections = self.board_connections.read(cx).handle();
        let worker_stop = stop.clone();
        thread::Builder::new()
            .name("alchitry-hw-debugger".to_owned())
            .spawn(move || {
                debugger_worker(
                    connections,
                    board,
                    device_index,
                    mode,
                    worker_stop,
                    cmd_rx,
                    evt_tx,
                );
            })
            .expect("spawn hardware debugger worker");

        self.connection = Some(ActiveDebuggerConnection {
            board,
            device_index,
            transport,
            baud,
            stop,
            commands: cmd_tx,
        });
        self.state.status_message = format!(
            "Connecting to {} #{} via {}…",
            board.name(),
            device_index + 1,
            match transport {
                ActiveTransportChoice::Jtag => "JTAG (USER4)",
                ActiveTransportChoice::Uart => "UART",
            }
        );
        self.active_tab = DebuggerViewTab::LiveCapture;

        let panel = cx.entity().downgrade();
        cx.spawn_in(window, async move |_, cx| {
            while let Ok(event) = evt_rx.recv().await {
                let alive = panel.update_in(cx, |panel, window, cx| {
                    panel.handle_worker_event(event, window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn disconnect(&mut self, reason: Option<&str>, cx: &mut Context<Self>) {
        if let Some(conn) = self.connection.take() {
            conn.stop.store(true, Ordering::Relaxed);
        }
        self.live_status = None;
        self.state.disconnect(reason);
        self.notify_tab_group(cx);
        cx.notify();
    }

    pub(crate) fn pause_for_load(&mut self, cx: &mut Context<Self>) {
        if !self.auto_reconnect_on_load {
            return;
        }
        if let Some(conn) = self.connection.take() {
            conn.stop.store(true, Ordering::Relaxed);
            self.paused_for_load = Some(PausedForLoad {
                board: conn.board,
                device_index: conn.device_index,
                transport: conn.transport,
                baud: conn.baud,
            });
            self.live_status = None;
            self.state
                .disconnect(Some("Paused while loading FPGA bitstream…"));
            self.notify_tab_group(cx);
            cx.notify();
        }
    }

    pub(crate) fn resume_after_load(&mut self, cx: &mut Context<Self>) {
        let Some(paused) = self.paused_for_load.take() else {
            return;
        };
        if !self.auto_reconnect_on_load || self.connection.is_some() {
            return;
        }
        self.reload_manifest_from_build_dir();
        self.board_connection
            .select(Some((paused.board, paused.device_index)));
        self.selected_transport = paused.transport;

        #[cfg(not(test))]
        {
            let window_handle = self.window_handle;
            self.state.status_message = "Reconnecting…".to_owned();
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
                        panel.state.status_message = format!("Reconnect failed: {error}");
                        panel.notify_tab_group(cx);
                        cx.notify();
                        return;
                    }
                    let target = (paused.board, paused.device_index);
                    let target_present = snapshot.has_board_at(paused.board, paused.device_index);
                    panel.board_connection.apply_snapshot(&snapshot);
                    if target_present {
                        panel.board_connection.select(Some(target));
                        let entity = cx.entity();
                        let _ = window_handle.update(cx, |_, window, cx| {
                            entity.update(cx, |panel, cx| {
                                panel.connect_with(
                                    paused.board,
                                    paused.device_index,
                                    paused.transport,
                                    paused.baud,
                                    window,
                                    cx,
                                );
                            });
                        });
                    } else {
                        panel.state.status_message = format!(
                            "Reconnect failed: {} · {} is no longer available",
                            paused.board.name(),
                            paused.device_index + 1
                        );
                        panel.notify_tab_group(cx);
                        cx.notify();
                    }
                });
            })
            .detach();
        }

        #[cfg(test)]
        {
            let _ = paused.baud;
            self.state.status_message = "Reconnected".to_owned();
            cx.notify();
        }
    }

    fn toggle_auto_reconnect(&mut self, cx: &mut Context<Self>) {
        self.auto_reconnect_on_load = !self.auto_reconnect_on_load;
        if !self.auto_reconnect_on_load && self.paused_for_load.take().is_some() {
            self.state.status_message = "Disconnected".to_owned();
        }
        cx.notify();
    }

    fn handle_worker_event(
        &mut self,
        event: DebuggerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DebuggerEvent::Connected { info, status } => {
                let manifest = self.state.manifest.clone().or_else(|| {
                    self.current_build_dir()
                        .and_then(|dir| load_debug_manifest(&dir).ok())
                });
                self.state.attach(info, manifest);
                self.live_status = Some(status);
                self.notify_tab_group(cx);
            }
            DebuggerEvent::Status(status) => {
                self.live_status = Some(status);
            }
            DebuggerEvent::CaptureComplete {
                status,
                capture,
                streaming_update,
            } => {
                self.live_status = Some(status);
                let wave = self.state.apply_decoded_capture(&capture);
                if !streaming_update {
                    self.capture_seq = self.capture_seq.wrapping_add(1);
                }
                let label = if streaming_update {
                    "Hardware Stream (Live)".to_owned()
                } else {
                    format!("Hardware Capture #{}", self.capture_seq)
                };
                let update_key = streaming_update.then_some("hardware-debugger::live-stream");
                let shell = self.shell.clone();
                let focus_waveform = !streaming_update;
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.open_hardware_capture_waveform(
                            label,
                            wave,
                            update_key,
                            focus_waveform,
                            window,
                            cx,
                        );
                    });
                });
            }
            DebuggerEvent::Error(err) => {
                self.state.status_message = format!("Error: {err}");
            }
            DebuggerEvent::Closed => {
                self.connection = None;
                self.live_status = None;
                if self.state.connected_info.is_some() {
                    self.state.disconnect(Some("Board connection closed."));
                }
                self.notify_tab_group(cx);
            }
        }
        cx.notify();
    }

    fn arm_capture(&mut self, cx: &mut Context<Self>) {
        let Some(conn) = &self.connection else {
            return;
        };
        let req = ArmCaptureRequest {
            enable_mask: self.state.build_enable_mask(),
            trigger_rules: self.state.build_trigger_rules(),
            post_trigger_words: self.state.post_trigger_words(),
            holdoff_count: self.state.holdoff_count,
            decim_div: self.state.decim_div,
            rle_enabled: self.state.rle_enabled,
            delta_enabled: self.state.delta_enabled,
            stream_mode: self.state.streaming_mode,
        };
        let _ = conn.commands.try_send(DebuggerCommand::ArmCapture(req));
        self.state.status_message = if self.state.streaming_mode {
            "Streaming live capture…".to_owned()
        } else {
            "Armed — waiting for trigger…".to_owned()
        };
        cx.notify();
    }

    fn force_trigger(&mut self, cx: &mut Context<Self>) {
        if let Some(conn) = &self.connection {
            let _ = conn.commands.try_send(DebuggerCommand::ForceTrigger);
            self.state.status_message = "Trigger forced — capturing…".to_owned();
            cx.notify();
        }
    }

    fn stop_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(conn) = &self.connection {
            let _ = conn.commands.try_send(DebuggerCommand::Stop);
            self.state.status_message = "Stopped.".to_owned();
            cx.notify();
        }
    }

    fn view_last_waveform(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wave) = self.state.last_waveform.clone() else {
            return;
        };
        let label = format!("Hardware Capture #{}", self.capture_seq.max(1));
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.open_hardware_capture_waveform(label, wave, None, true, window, cx);
            });
        });
    }

    fn render_toolbar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let connected = self.connection.is_some();
        let has_core = self.state.connected_info.is_some();
        let is_running = self.live_status.as_ref().is_some_and(|s| {
            matches!(
                s.state,
                CaptureState::Armed | CaptureState::PostTrigger | CaptureState::Streaming
            )
        });

        let panel_for_transport = cx.weak_entity();
        let transport_slider = MultiSlider::new(
            "dbg-transport-slider",
            vec![
                MultiSliderOption::new(ActiveTransportChoice::Jtag, "JTAG", "dbg-transport-jtag")
                    .tooltip("JTAG USER4 transport (Artix-7 Au/Pt)"),
                MultiSliderOption::new(ActiveTransportChoice::Uart, "UART", "dbg-transport-uart")
                    .tooltip("UART serial transport"),
            ],
            self.selected_transport,
            move |choice, _window, cx| {
                let _ = panel_for_transport.update(cx, |this, cx| {
                    if this.selected_transport != choice {
                        this.selected_transport = choice;
                        cx.notify();
                    }
                });
            },
        )
        .compact()
        .disabled(connected)
        .render(window, cx);

        let base_connection_controls = BoardConnectionControls::new(
            cx.entity(),
            "dbg-device-picker",
            "dbg-connect-toggle",
            "dbg-auto-reconnect-toggle",
            &self.board_connection,
            connected,
            self.auto_reconnect_on_load,
            |panel, device, _, cx| {
                panel.board_connection.select(Some(device));
                if device.0.family() != FpgaFamily::Artix7 {
                    panel.selected_transport = ActiveTransportChoice::Uart;
                }
                cx.notify();
            },
            |panel, window, cx| panel.connect(window, cx),
            |panel, _, cx| panel.disconnect(None, cx),
            |panel, _, cx| panel.toggle_auto_reconnect(cx),
        );
        let connection_controls = if self.selected_transport == ActiveTransportChoice::Uart {
            SerialBoardConnectionControls::new(base_connection_controls, self.baud_input.clone())
                .render(cx)
        } else {
            base_connection_controls.render(cx)
        };

        let arm_btn = primary_button(
            "dbg-arm-capture",
            if self.state.streaming_mode {
                "Start Stream"
            } else {
                "Arm"
            },
            cx,
        )
        .small()
        .flex_shrink_0()
        .disabled_flat(!has_core)
        .icon(Icon::default().path("alchitry/icons/play.svg"))
        .on_click(cx.listener(|this, _, _, cx| this.arm_capture(cx)));

        let force_btn = secondary_button("dbg-force-trigger", "Force Trigger", cx)
            .small()
            .flex_shrink_0()
            .disabled_flat(!has_core || self.state.streaming_mode)
            .on_click(cx.listener(|this, _, _, cx| this.force_trigger(cx)));

        let stop_btn = secondary_button("dbg-stop-capture", "Stop", cx)
            .small()
            .flex_shrink_0()
            .disabled_flat(!has_core || !is_running)
            .icon(Icon::default().path("alchitry/icons/pause.svg"))
            .on_click(cx.listener(|this, _, _, cx| this.stop_capture(cx)));

        let view_wave_btn = secondary_button("dbg-open-waveform", "View Waveform", cx)
            .small()
            .flex_shrink_0()
            .disabled_flat(self.state.last_waveform.is_none())
            .icon(Icon::default().path("alchitry/icons/chart.svg"))
            .on_click(cx.listener(|this, _, window, cx| this.view_last_waveform(window, cx)));

        let panel_for_tabs = cx.weak_entity();
        let tab_slider = multi_slider_compact(
            "dbg-tab-slider",
            vec![
                MultiSliderOption::new(
                    DebuggerViewTab::LiveCapture,
                    "Live Capture",
                    "dbg-tab-live",
                ),
                MultiSliderOption::new(DebuggerViewTab::ProbeSetup, "Probe Setup", "dbg-tab-setup"),
            ],
            self.active_tab,
            window,
            cx,
            move |target, _window, cx| {
                let _ = panel_for_tabs.update(cx, |this, cx| {
                    if this.active_tab != target {
                        this.active_tab = target;
                        cx.notify();
                    }
                });
            },
        );

        let toolbar_content = div()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .px_2p5()
            .py_1p5()
            .font_family(theme.font_family.clone())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(tab_slider)
                    .child(div().w(px(1.)).h(px(18.)).mx_1().bg(theme.border))
                    .child(transport_slider)
                    .child(connection_controls),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(arm_btn)
                    .child(force_btn)
                    .child(stop_btn)
                    .child(view_wave_btn),
            );

        div()
            .id("hardware-debugger-toolbar")
            .test_support()
            .relative()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("hardware-debugger-toolbar-scroll")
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
            .horizontal_scrollbar(self.toolbar_scroll.scroll_handle())
            .into_any_element()
    }

    fn render_live_capture_view(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let depth = self.state.effective_uncompressed_depth();
        let active_bits = self.state.enabled_bit_count();
        let masking_enabled = self.state.supports_signal_masking();
        let supports_rle = self.state.supports_rle();
        let supports_stream = self.state.supports_streaming();
        let is_full = self
            .state
            .connected_info
            .as_ref()
            .is_some_and(|i| i.profile == DebugProfile::Full);

        let (state_label, state_color) = match self.live_status.as_ref().map(|s| s.state) {
            Some(CaptureState::Idle) => ("Idle", theme.muted_foreground),
            Some(CaptureState::Armed) => ("Armed", theme.warning),
            Some(CaptureState::PostTrigger) => ("Post-Trigger", theme.primary),
            Some(CaptureState::Done) => ("Done", theme.success),
            Some(CaptureState::Streaming) => ("Streaming", theme.success),
            _ => ("Disconnected", theme.muted_foreground),
        };

        let panel_for_pre_trig = cx.weak_entity();
        let pre_trigger_slider = MultiSlider::new_optional(
            "dbg-pre-trigger-slider",
            PRE_TRIGGER_PRESETS
                .iter()
                .copied()
                .map(|pct| {
                    MultiSliderOption::new(pct, format!("{pct}%"), format!("dbg-pre-trigger-{pct}"))
                        .tooltip(format!("Set pre-trigger buffer to {pct}%"))
                })
                .collect(),
            Some(self.state.pre_trigger_percent),
            move |pct, _window, cx| {
                let _ = panel_for_pre_trig.update(cx, |this, cx| {
                    if this.state.pre_trigger_percent != pct {
                        this.state.pre_trigger_percent = pct;
                        cx.notify();
                    }
                });
            },
        )
        .compact()
        .render(window, cx);

        let capture_mode_slider = supports_stream.then(|| {
            let panel = cx.weak_entity();
            multi_slider_compact(
                "dbg-capture-mode-slider",
                vec![
                    MultiSliderOption::new(false, "Trigger", "dbg-mode-trigger")
                        .tooltip("Capture a single triggered buffer"),
                    MultiSliderOption::new(true, "Stream", "dbg-mode-stream")
                        .tooltip("Continuously stream live captures"),
                ],
                self.state.streaming_mode,
                window,
                cx,
                move |streaming, _window, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        if this.state.streaming_mode != streaming {
                            this.state.streaming_mode = streaming;
                            cx.notify();
                        }
                    });
                },
            )
        });

        let status_strip = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.secondary.alpha(0.35))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("dbg-fsm-state")
                            .test_support()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(state_color.alpha(0.16))
                            .text_color(state_color)
                            .text_xs()
                            .font_semibold()
                            .child(state_label),
                    )
                    .child(
                        div()
                            .id("dbg-status-message")
                            .test_support()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.state.status_message.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("dbg-depth-readout")
                            .test_support()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.foreground)
                            .child(format!(
                                "Active: {active_bits}b  •  Est. Depth: {depth} samples"
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Pre-trigger:"),
                            )
                            .child(pre_trigger_slider),
                    )
                    .when(supports_rle, |el| {
                        let rle_on = self.state.rle_enabled;
                        el.child(
                            toggle_button(
                                "dbg-toggle-rle",
                                if rle_on { "RLE: On" } else { "RLE: Off" },
                                rle_on,
                                cx,
                            )
                            .xsmall()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.rle_enabled = !this.state.rle_enabled;
                                cx.notify();
                            })),
                        )
                    })
                    .when(is_full && supports_rle && self.state.rle_enabled, |el| {
                        let delta_on = self.state.delta_enabled;
                        el.child(
                            toggle_button(
                                "dbg-toggle-delta",
                                if delta_on { "Delta: On" } else { "Delta: Off" },
                                delta_on,
                                cx,
                            )
                            .xsmall()
                            .tooltip("Toggle sparse-byte delta compression (Full profile)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.state.delta_enabled = !this.state.delta_enabled;
                                cx.notify();
                            })),
                        )
                    })
                    .children(capture_mode_slider),
            );

        let mismatch_banner = self.state.schema_mismatch.then(|| {
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .bg(theme.danger.alpha(0.12))
                .border_b_1()
                .border_color(theme.danger.alpha(0.35))
                .text_xs()
                .text_color(theme.danger)
                .child("Bitstream schema hash does not match build/debug_manifest.json — rebuild and reload your FPGA to keep signal names in sync.")
        });

        let mut rows_col = div().flex().flex_col().gap_1().p_3().w_full();
        if self.state.rows.is_empty() {
            rows_col = rows_col.child(
                div()
                    .p_6()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.alpha(0.25))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .child("No hardware debugger probes loaded yet"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("1. Open the Probe Setup tab to select Lucid signals and enable instrumentation in debug.json."),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("2. Build and load your project onto an Alchitry board (Au/Au+/Pt over JTAG USER4, or Cu over UART)."),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("3. Click Connect, configure triggers or disable signals to reclaim BRAM depth, and press Arm."),
                    )
                    .child(
                        div().pt_1().child(
                            primary_button("dbg-go-to-setup", "Configure Probes (Probe Setup)", cx)
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.active_tab = DebuggerViewTab::ProbeSetup;
                                    cx.notify();
                                })),
                        ),
                    ),
            );
        } else {
            for (idx, row) in self.state.rows.iter().enumerate() {
                let en_label = if row.enabled { "On" } else { "Off" };
                let trig_label = trigger_rule_badge(row.trigger_rule);
                let radix_label = radix_badge(row.radix);
                rows_col = rows_col.child(
                    div()
                        .id(("dbg-row", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .bg(if row.enabled {
                            theme.background
                        } else {
                            theme.muted.alpha(0.22)
                        })
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    toggle_button(("dbg-en", idx), en_label, row.enabled, cx)
                                        .xsmall()
                                        .disabled_flat(!masking_enabled)
                                        .tooltip(if masking_enabled {
                                            "Toggle capture enable to reclaim BRAM depth for other signals"
                                        } else {
                                            "Signal masking requires Balanced or Full profile (Simple captures all bits)"
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.toggle_signal_enabled(idx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_sm()
                                        .text_color(if row.enabled {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .child(row.lucid_path.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("[{}b]", row.width)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    ghost_button(("dbg-radix", idx), radix_label)
                                        .xsmall()
                                        .tooltip("Cycle waveform display radix")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.state.cycle_signal_radix(idx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    toggle_button(
                                        ("dbg-trig", idx),
                                        format!("Trig: {trig_label}"),
                                        row.trigger_rule != TriggerRule::DontCare,
                                        cx,
                                    )
                                    .xsmall()
                                    .tooltip("Cycle trigger rule (X, 0, 1, Rise, Fall, Any)")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.cycle_trigger_rule(idx);
                                        cx.notify();
                                    })),
                                ),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(status_strip)
            .children(mismatch_banner)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("hardware-debugger-live-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .child(rows_col)
                            .smooth_scroll(&self.body_scroll),
                    )
                    .vertical_scrollbar(self.body_scroll.scroll_handle()),
            )
            .into_any_element()
    }

    fn render_probe_setup_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.refresh_project_signal_tree();
        let theme = cx.theme().clone();
        let project_info = self.current_project_info();
        let board_label = match project_info.as_ref() {
            Some((_, Some(b))) => {
                let resolved_prof = self.config.profile.resolve_for_board(*b);
                let resolved_trans = self.config.transport.resolve_for_board(*b);
                format!(
                    "Board: {} (Auto → {:?} / {:?})",
                    b.name(),
                    resolved_prof,
                    resolved_trans
                )
            }
            Some((_, None)) => "Board: Unspecified".to_owned(),
            None => "No project open".to_owned(),
        };

        let selected_signals: Vec<DebugProbeSignal> = self
            .config
            .domains
            .first()
            .map(|d| d.signals.clone())
            .unwrap_or_default();
        let selected_paths: HashSet<String> =
            selected_signals.iter().map(|s| s.path.clone()).collect();

        let filter_lower = self.signal_filter.trim().to_ascii_lowercase();
        let mut visible_tree_rows = Vec::new();
        let total_project_signals = self
            .cached_signal_tree
            .as_ref()
            .map_or(0, count_tree_signals);
        if let Some(root) = self.cached_signal_tree.as_ref() {
            flatten_visible_signal_tree(
                root,
                0,
                &filter_lower,
                &self.expanded_tree_nodes,
                &selected_paths,
                &mut visible_tree_rows,
            );
        }

        let panel_for_profile = cx.weak_entity();
        let profile_slider = multi_slider_compact(
            "dbg-prof-slider",
            vec![
                MultiSliderOption::new(DebugProfileChoice::Auto, "Auto", "dbg-prof-auto"),
                MultiSliderOption::new(DebugProfileChoice::Simple, "Simple", "dbg-prof-simple"),
                MultiSliderOption::new(
                    DebugProfileChoice::Balanced,
                    "Balanced",
                    "dbg-prof-balanced",
                ),
                MultiSliderOption::new(DebugProfileChoice::Full, "Full", "dbg-prof-full"),
            ],
            self.config.profile,
            window,
            cx,
            move |choice, _window, cx| {
                let _ = panel_for_profile.update(cx, |this, cx| {
                    if this.config.profile != choice {
                        this.config.profile = choice;
                        this.save_debug_config(cx);
                    }
                });
            },
        );

        let panel_for_transport = cx.weak_entity();
        let transport_slider = multi_slider_compact(
            "dbg-tr-slider",
            vec![
                MultiSliderOption::new(DebugTransportChoice::Auto, "Auto", "dbg-tr-auto"),
                MultiSliderOption::new(DebugTransportChoice::Jtag, "JTAG", "dbg-tr-jtag"),
                MultiSliderOption::new(DebugTransportChoice::Uart, "UART", "dbg-tr-uart"),
                MultiSliderOption::new(DebugTransportChoice::Spi, "SPI", "dbg-tr-spi"),
                MultiSliderOption::new(DebugTransportChoice::Ft, "Ft", "dbg-tr-ft"),
            ],
            self.config.transport,
            window,
            cx,
            move |choice, _window, cx| {
                let _ = panel_for_transport.update(cx, |this, cx| {
                    if this.config.transport != choice {
                        this.config.transport = choice;
                        this.save_debug_config(cx);
                    }
                });
            },
        );

        let panel_for_depth = cx.weak_entity();
        let ram_depth_slider = MultiSlider::new_optional(
            "dbg-ram-depth-slider",
            RAM_DEPTH_PRESETS
                .iter()
                .copied()
                .map(|depth| {
                    MultiSliderOption::new(
                        depth,
                        format!("{depth}"),
                        format!("dbg-ram-depth-{depth}"),
                    )
                    .tooltip(format!("Set BRAM capture depth to {depth} words"))
                })
                .collect(),
            Some(self.config.ram_depth),
            move |depth, _window, cx| {
                let _ = panel_for_depth.update(cx, |this, cx| {
                    if this.config.ram_depth != depth {
                        this.config.ram_depth = depth;
                        this.save_debug_config(cx);
                    }
                });
            },
        )
        .compact()
        .render(window, cx);

        let settings_card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary.alpha(0.25))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                toggle_button(
                                    "dbg-enable-instrumentation",
                                    if self.config.enabled {
                                        "Instrumentation: Enabled"
                                    } else {
                                        "Instrumentation: Disabled"
                                    },
                                    self.config.enabled,
                                    cx,
                                )
                                .small()
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.config.enabled = !this.config.enabled;
                                        this.save_debug_config(cx);
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(board_label),
                            ),
                    )
                    .child(
                        primary_button("dbg-build-project", "Build with Debugger", cx)
                            .small()
                            .disabled_flat(project_info.is_none())
                            .icon(Icon::default().path("alchitry/icons/build.svg"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.sync_domain_metadata_from_inputs(cx);
                                window.dispatch_action(Box::new(BuildProject), cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Profile:"),
                            )
                            .child(profile_slider),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Transport:"),
                            )
                            .child(transport_slider),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("RAM Depth (words):"),
                            )
                            .child(ram_depth_slider),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Clock:"),
                            )
                            .child(
                                div()
                                    .w(px(80.))
                                    .child(text_input(&self.clock_input).xsmall()),
                            )
                            .child(
                                div()
                                    .w(px(64.))
                                    .child(text_input(&self.freq_mhz_input).xsmall()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("MHz"),
                            ),
                    ),
            )
            .children(
                self.config_feedback
                    .clone()
                    .map(|msg| div().text_xs().text_color(theme.primary).child(msg)),
            );

        let mut selected_list =
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .p_3()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .child(format!("Selected Probes ({})", selected_signals.len())),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(
                            "Stored in debug.json — widths inferred automatically at build",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .flex_1()
                                .child(text_input(&self.custom_signal_input).small()),
                        )
                        .child(
                            secondary_button("dbg-add-custom-signal", "Add", cx)
                                .small()
                                .icon(Icon::default().path("alchitry/icons/add.svg"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_custom_signal_from_input(window, cx);
                                })),
                        ),
                );

        if selected_signals.is_empty() {
            selected_list = selected_list.child(
                div()
                    .py_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No probes selected yet. Pick signals from your project below or type any Lucid hierarchical path above."),
            );
        } else {
            for (idx, sig) in selected_signals.iter().enumerate() {
                let radix_label = sig.radix.as_deref().unwrap_or("hex");
                selected_list = selected_list.child(
                    div()
                        .id(("dbg-selected-probe", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(theme.secondary.alpha(0.35))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .child(sig.path.clone()),
                                )
                                .children(sig.width.map(|w| {
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("[{w}b]"))
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    ghost_button(("dbg-cfg-radix", idx), radix_label)
                                        .xsmall()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.cycle_probe_config_radix(idx, cx);
                                        })),
                                )
                                .child(
                                    icon_button(
                                        ("dbg-cfg-remove", idx),
                                        Icon::default().path("alchitry/icons/close.svg"),
                                        "Remove Probe",
                                    )
                                    .xsmall()
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.remove_probe_signal(idx, cx);
                                        },
                                    )),
                                ),
                        ),
                );
            }
        }

        let has_expanded = !self.expanded_tree_nodes.is_empty() && filter_lower.is_empty();
        let mut browser_card = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .pb_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .child(format!("Project Signals ({total_project_signals})")),
                            )
                            .when(has_expanded, |el| {
                                el.child(
                                    ghost_button("dbg-tree-collapse-all", "Collapse All")
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.expanded_tree_nodes.clear();
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(240.))
                            .child(text_input(&self.signal_filter_input).xsmall()),
                    ),
            );

        if visible_tree_rows.is_empty() {
            browser_card = browser_card.child(
                div()
                    .py_2()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if project_info.is_none() {
                        "Open a Lucid project to browse signals."
                    } else {
                        "No matching signals in the current design hierarchy."
                    }),
            );
        } else {
            let hover_bg = theme.muted.alpha(0.35);
            let mut node_idx = 0usize;
            let mut sig_idx = 0usize;
            for row in visible_tree_rows {
                match row {
                    VisibleSignalTreeRow::Module {
                        node_id,
                        instance_label,
                        module_name,
                        depth,
                        expanded,
                        signal_count,
                        child_count,
                        probed_count,
                    } => {
                        let idx = node_idx;
                        node_idx += 1;
                        let toggle_id = node_id.clone();
                        let show_type = instance_label != module_name;
                        let summary = match (signal_count, child_count) {
                            (s, 0) => format!("{s} sig"),
                            (0, c) => format!("{c} inst"),
                            (s, c) => format!("{s} sig · {c} inst"),
                        };
                        browser_card = browser_card.child(
                            div()
                                .id(("dbg-tree-node", idx))
                                .test_support()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .pl(px(depth as f32 * 16.0 + 4.0))
                                .pr_2()
                                .py_1()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(move |el| el.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_tree_node_expanded(&toggle_id, cx);
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .min_w_0()
                                        .child(
                                            Icon::new(if expanded {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            })
                                            .xsmall()
                                            .text_color(theme.muted_foreground),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_xs()
                                                .font_semibold()
                                                .text_color(theme.foreground)
                                                .child(instance_label),
                                        )
                                        .when(show_type, |el| {
                                            el.child(
                                                div()
                                                    .font_family(theme.mono_font_family.clone())
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!(": {module_name}")),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .flex_shrink_0()
                                        .when(probed_count > 0, |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(theme.primary.alpha(0.16))
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(theme.primary)
                                                    .child(format!("{probed_count} probed")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_foreground)
                                                .child(summary),
                                        ),
                                ),
                        );
                    }
                    VisibleSignalTreeRow::Signal {
                        local_name,
                        full_path,
                        kind_label,
                        width_hint,
                        depth,
                        checked,
                    } => {
                        let idx = sig_idx;
                        sig_idx += 1;
                        let check_path = full_path.clone();
                        let row_path = full_path;
                        browser_card = browser_card.child(
                            div()
                                .id(("dbg-signal-row", idx))
                                .test_support()
                                .flex()
                                .items_center()
                                .gap_2()
                                .pl(px(depth as f32 * 16.0 + 20.0))
                                .pr_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(move |el| el.bg(hover_bg))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_probe_signal_selected(&row_path, !checked, cx);
                                }))
                                .child(
                                    Checkbox::new(("dbg-signal-check", idx))
                                        .checked(checked)
                                        .accessibility_label(format!("Probe signal {check_path}"))
                                        .on_click(cx.listener(
                                            move |this, next_checked: &bool, _, cx| {
                                                cx.stop_propagation();
                                                this.set_probe_signal_selected(
                                                    &check_path,
                                                    *next_checked,
                                                    cx,
                                                );
                                            },
                                        )),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .child(
                                            div()
                                                .text_color(if checked {
                                                    theme.primary
                                                } else {
                                                    theme.foreground
                                                })
                                                .child(local_name),
                                        )
                                        .children(width_hint.map(|w| {
                                            div().text_color(theme.muted_foreground).child(w)
                                        })),
                                )
                                .child(
                                    div()
                                        .px_1()
                                        .rounded_sm()
                                        .bg(theme.muted.alpha(0.55))
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(kind_label),
                                ),
                        );
                    }
                }
            }
        }

        let content = div()
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .w_full()
            .child(settings_card)
            .child(selected_list)
            .child(browser_card);

        div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(
                div()
                    .id("hardware-debugger-setup-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .child(content)
                    .smooth_scroll(&self.body_scroll),
            )
            .vertical_scrollbar(self.body_scroll.scroll_handle())
            .into_any_element()
    }
}

impl Render for HardwareDebuggerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let toolbar = self.render_toolbar(window, cx);
        let body = match self.active_tab {
            DebuggerViewTab::LiveCapture => self.render_live_capture_view(window, cx),
            DebuggerViewTab::ProbeSetup => self.render_probe_setup_view(window, cx),
        };

        div()
            .id("hardware-debugger-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(theme.font_family)
            .child(toolbar)
            .child(body)
    }
}

fn trigger_rule_badge(rule: TriggerRule) -> &'static str {
    match rule {
        TriggerRule::DontCare => "X",
        TriggerRule::Low => "0",
        TriggerRule::High => "1",
        TriggerRule::Rising => "Rise",
        TriggerRule::Falling => "Fall",
        TriggerRule::AnyEdge => "Any",
    }
}

fn radix_badge(radix: ValueRadix) -> &'static str {
    match radix {
        ValueRadix::Hex => "Hex",
        ValueRadix::UnsignedDec => "Uint",
        ValueRadix::SignedDec => "Int",
        ValueRadix::Binary => "Bin",
        ValueRadix::Ascii => "ASCII",
        ValueRadix::Analog => "Analog",
        ValueRadix::Enum => "Enum",
    }
}

enum VisibleSignalTreeRow {
    Module {
        node_id: String,
        instance_label: String,
        module_name: String,
        depth: usize,
        expanded: bool,
        signal_count: usize,
        child_count: usize,
        probed_count: usize,
    },
    Signal {
        local_name: String,
        full_path: String,
        kind_label: &'static str,
        width_hint: Option<String>,
        depth: usize,
        checked: bool,
    },
}

fn build_signal_tree(
    node: &HierarchyNode,
    prefix: &str,
    depth: usize,
    documents: &crate::services::document::DocumentStore,
    hierarchy: &DesignHierarchy,
) -> Option<SignalTreeNode> {
    if node.is_cycle || depth > MAX_HIERARCHY_DEPTH {
        return None;
    }

    let mut signals = Vec::new();
    let mut seen_local = HashSet::new();
    if let Some(def) = node.definition
        && let Some(doc) = documents.get(def.file)
        && doc.language == Language::Lucid
    {
        let raw_signals = extract_lucid_module_signals(&doc.text, &node.module_name);
        collect_module_signal_leaves(
            &raw_signals,
            prefix,
            hierarchy,
            &mut seen_local,
            &mut signals,
        );
    }

    let mut children = Vec::new();
    for child in &node.children {
        let seg = if child.array_dims.is_empty() {
            child.instance_name.clone()
        } else {
            format!("{}[0]", child.instance_name)
        };
        let next_prefix = if prefix.is_empty() {
            seg
        } else {
            format!("{prefix}.{seg}")
        };
        if let Some(child_node) =
            build_signal_tree(child, &next_prefix, depth + 1, documents, hierarchy)
        {
            children.push(child_node);
        }
    }

    if signals.is_empty() && children.is_empty() {
        return None;
    }

    let instance_label = if depth == 0 {
        node.module_name.clone()
    } else if node.array_dims.is_empty() {
        node.instance_name.clone()
    } else {
        format!("{}[0]", node.instance_name)
    };

    Some(SignalTreeNode {
        node_id: prefix.to_owned(),
        instance_label,
        module_name: node.module_name.clone(),
        signals,
        children,
    })
}

#[derive(Clone, Debug)]
struct RawModuleSignal {
    name: String,
    kind_label: &'static str,
    suffix: &'static str,
    raw_width: Option<String>,
}

fn format_lucid_width(width: Option<lucid_syntax::ast::SignalWidth>) -> Option<String> {
    let width = width?;
    let text = width.syntax().text().to_string();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn collect_lucid_ports(port_list: lucid_syntax::ast::PortList, out: &mut Vec<RawModuleSignal>) {
    for port in port_list.ports() {
        let Some(pname) = port.name() else {
            continue;
        };
        let name = pname.text();
        if name.is_empty() {
            continue;
        }
        let kind_label = match port
            .direction()
            .and_then(|dir| dir.token())
            .map(|tok| tok.kind())
        {
            Some(lucid_syntax::SyntaxKind::INPUT_KW) => "in",
            Some(lucid_syntax::SyntaxKind::OUTPUT_KW) => "out",
            Some(lucid_syntax::SyntaxKind::INOUT_KW) => "inout",
            _ => "port",
        };
        out.push(RawModuleSignal {
            name,
            kind_label,
            suffix: "",
            raw_width: format_lucid_width(port.width()),
        });
    }
}

fn collect_lucid_body_signals(syntax: &lucid_syntax::SyntaxNode, out: &mut Vec<RawModuleSignal>) {
    for child in syntax.children() {
        if let Some(sig) = lucid_syntax::ast::SigDec::cast(child.clone()) {
            if let Some(name) = sig.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(RawModuleSignal {
                        name: text,
                        kind_label: "sig",
                        suffix: "",
                        raw_width: format_lucid_width(sig.width()),
                    });
                }
            }
        } else if let Some(dff) = lucid_syntax::ast::DffDec::cast(child.clone()) {
            if let Some(name) = dff.name() {
                let text = name.text();
                if !text.is_empty() {
                    out.push(RawModuleSignal {
                        name: text,
                        kind_label: "dff",
                        suffix: ".q",
                        raw_width: format_lucid_width(dff.width()),
                    });
                }
            }
        } else if let Some(block) = lucid_syntax::ast::AssignBlock::cast(child) {
            collect_lucid_body_signals(block.syntax(), out);
        }
    }
}

fn extract_lucid_module_signals(text: &str, module_name: &str) -> Vec<RawModuleSignal> {
    let parsed = lucid_syntax::parse(text);
    let mut modules: Vec<(
        String,
        Option<lucid_syntax::ast::PortList>,
        Option<lucid_syntax::SyntaxNode>,
    )> = Vec::new();
    for item in parsed.tree().items() {
        match item {
            lucid_syntax::ast::Item::Module(module) => {
                if let Some(name) = module.name().map(|n| n.text())
                    && !name.is_empty()
                {
                    modules.push((
                        name,
                        module.port_list(),
                        module.body().map(|b| b.syntax().clone()),
                    ));
                }
            }
            lucid_syntax::ast::Item::HlsModule(module) => {
                if let Some(name) = module.name().map(|n| n.text())
                    && !name.is_empty()
                {
                    modules.push((
                        name,
                        module.port_list(),
                        module.body().map(|b| b.syntax().clone()),
                    ));
                }
            }
            lucid_syntax::ast::Item::Global(_) => {}
        }
    }
    let chosen = modules
        .iter()
        .find(|(name, _, _)| name == module_name)
        .or_else(|| modules.first());
    let Some((_, port_list, body)) = chosen else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(port_list) = port_list {
        collect_lucid_ports(port_list.clone(), &mut out);
    }
    if let Some(body) = body {
        collect_lucid_body_signals(body, &mut out);
    }
    out
}

fn collect_module_signal_leaves(
    items: &[RawModuleSignal],
    prefix: &str,
    hierarchy: &DesignHierarchy,
    seen: &mut HashSet<String>,
    out: &mut Vec<SignalTreeLeaf>,
) {
    for item in items {
        let local_name = format!("{}{}", item.name, item.suffix);
        let full_path = if prefix.is_empty() {
            local_name.clone()
        } else {
            format!("{prefix}.{local_name}")
        };
        let resolved = hierarchy.resolved_signal_width(prefix, &local_name);
        let width_hint = match (resolved, item.raw_width.as_deref()) {
            // Keep scalar 1-bit declarations (e.g. `input clk`, `sig rst`) uncluttered.
            (Some("[1]"), None) => None,
            // Always prefer elaborated widths (including `[1]` when parameterized, e.g. `out[OUT_SIZE]` with OUT_SIZE = 1).
            (Some(w), _) => Some(w.to_owned()),
            // Fall back to syntactic detail if elaboration could not resolve this instance.
            (None, raw) => raw.map(str::to_owned),
        };
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name,
                full_path,
                kind_label: item.kind_label,
                width_hint,
            });
        }
    }
}

fn count_tree_signals(node: &SignalTreeNode) -> usize {
    node.signals.len() + node.children.iter().map(count_tree_signals).sum::<usize>()
}

fn count_tree_probed(node: &SignalTreeNode, selected: &HashSet<String>) -> usize {
    let own = node
        .signals
        .iter()
        .filter(|s| selected.contains(&s.full_path))
        .count();
    own + node
        .children
        .iter()
        .map(|child| count_tree_probed(child, selected))
        .sum::<usize>()
}

fn tree_matches_filter(node: &SignalTreeNode, filter_lower: &str) -> bool {
    if filter_lower.is_empty() {
        return true;
    }
    node.signals.iter().any(|sig| {
        sig.full_path.to_ascii_lowercase().contains(filter_lower)
            || sig.local_name.to_ascii_lowercase().contains(filter_lower)
    }) || node
        .children
        .iter()
        .any(|child| tree_matches_filter(child, filter_lower))
}

fn flatten_visible_signal_tree(
    node: &SignalTreeNode,
    depth: usize,
    filter_lower: &str,
    expanded_nodes: &HashSet<String>,
    selected_paths: &HashSet<String>,
    out: &mut Vec<VisibleSignalTreeRow>,
) {
    let filtering = !filter_lower.is_empty();
    if filtering && !tree_matches_filter(node, filter_lower) {
        return;
    }

    let expanded = filtering || expanded_nodes.contains(&node.node_id);
    out.push(VisibleSignalTreeRow::Module {
        node_id: node.node_id.clone(),
        instance_label: node.instance_label.clone(),
        module_name: node.module_name.clone(),
        depth,
        expanded,
        signal_count: node.signals.len(),
        child_count: node.children.len(),
        probed_count: count_tree_probed(node, selected_paths),
    });

    if !expanded {
        return;
    }

    for sig in &node.signals {
        if filtering
            && !sig.full_path.to_ascii_lowercase().contains(filter_lower)
            && !sig.local_name.to_ascii_lowercase().contains(filter_lower)
        {
            continue;
        }
        out.push(VisibleSignalTreeRow::Signal {
            local_name: sig.local_name.clone(),
            full_path: sig.full_path.clone(),
            kind_label: sig.kind_label,
            width_hint: sig.width_hint.clone(),
            depth,
            checked: selected_paths.contains(&sig.full_path),
        });
    }

    for child in &node.children {
        flatten_visible_signal_tree(
            child,
            depth + 1,
            filter_lower,
            expanded_nodes,
            selected_paths,
            out,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use alchitry_project::{FileRole, Workspace};

    use super::{SignalTreeLeaf, collect_module_signal_leaves, extract_lucid_module_signals};

    #[test]
    fn signal_tree_uses_resolved_widths_per_instance() {
        let child_src = r#"
module child #(
    OUT_SIZE = 4 : OUT_SIZE > 0
)(
    input clk,
    output out[OUT_SIZE]
) {
    .clk(clk) {
        dff cnt[OUT_SIZE]
    }
    always {
        cnt.d = cnt.q + 1
        out = cnt.q
    }
}
"#;
        let top_src = r#"
module top (
    input clk,
    output led[8]
) {
    .clk(clk) {
        child c8(#OUT_SIZE(8))
        child c1(#OUT_SIZE(1))
    }
    always {
        led = c8.out ^ {7b0, c1.out[0]}
    }
}
"#;
        let mut ws = Workspace::new_empty();
        ws.upsert_file("source/child.luc", child_src, FileRole::Source)
            .unwrap();
        ws.upsert_file("source/top.luc", top_src, FileRole::Source)
            .unwrap();
        ws.set_top(Some("top".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let raw_signals = extract_lucid_module_signals(child_src, "child");

        let mut seen_c8 = HashSet::new();
        let mut leaves_c8: Vec<SignalTreeLeaf> = Vec::new();
        collect_module_signal_leaves(&raw_signals, "c8", &hierarchy, &mut seen_c8, &mut leaves_c8);
        assert_eq!(
            leaves_c8
                .iter()
                .map(|l| (l.local_name.as_str(), l.width_hint.as_deref()))
                .collect::<Vec<_>>(),
            vec![("clk", None), ("out", Some("[8]")), ("cnt.q", Some("[8]")),]
        );

        let mut seen_c1 = HashSet::new();
        let mut leaves_c1: Vec<SignalTreeLeaf> = Vec::new();
        collect_module_signal_leaves(&raw_signals, "c1", &hierarchy, &mut seen_c1, &mut leaves_c1);
        assert_eq!(
            leaves_c1
                .iter()
                .map(|l| (l.local_name.as_str(), l.width_hint.as_deref()))
                .collect::<Vec<_>>(),
            vec![("clk", None), ("out", Some("[1]")), ("cnt.q", Some("[1]")),]
        );
    }
}
