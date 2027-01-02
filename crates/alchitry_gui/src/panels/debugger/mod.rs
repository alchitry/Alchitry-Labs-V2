//! Hardware Debugger dock panel for configuring probes (`debug.json`),
//! triggers, live RAM depth reclamation, and embedded waveform captures on
//! connected Alchitry boards.

pub(crate) mod canvas;
mod capture_view;
mod constraints_cache;
mod probe_setup;
mod signal_tree;
pub(crate) mod state;
pub(crate) mod worker;

#[cfg(not(test))]
use std::time::Duration;
use std::{
    cell::{Cell, RefCell},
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
use alchitry_interface::debugger::{CaptureState, CoreStatus, DEFAULT_DEBUG_TCK_HZ};
use alchitry_project::{DebugConfig, DebugProbeDomain, DebugProbeSignal};
use gpui_kit::{
    base::TestSupportExt as _,
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{InputEvent, InputState},
        resizable::ResizableState,
    },
    prelude::FluentBuilder as _,
    *,
};

use constraints_cache::CachedLiveConstraints;
use signal_tree::{
    SignalTreeNode, build_signal_tree, default_clock_signal_from_tree, validate_manual_probe_expr,
};
pub(crate) use signal_tree::{collect_debug_probe_paths, default_clock_signal_for_project};
pub(crate) use state::HardwareDebuggerState;
use worker::{
    ArmCaptureRequest, DebuggerCommand, DebuggerEvent, DebuggerTransportMode, StreamTelemetry,
    StreamingFrame, StreamingFrameSlot, debugger_worker,
};

use crate::{
    panels::simulation::state::{ExpandedBitsCache, VIEWPORT_FULL_SPAN_END_TOL, WaveformViewport},
    services::board_connections::{BoardConnections, BoardSnapshot},
    ui::{
        BoardConnectionState, LabsButtonExt, MultiSlider, MultiSliderOption, SmoothScrollHandle,
        fading_tab_close_button, tab_close_button, toggle_button,
        waveform_graph::DragPanInteraction,
    },
    workspace::{SharedWorkspace, WorkspaceShell},
};

/// Shared single-row height for the Probe Setup and Capture main toolbars.
/// Scales with `window.rem_size()` so medium-sized `BoardConnectionControls`
/// (`2rem` tall + drop shadow) and the fixed-px `30px` `MultiSlider` fit
/// cleanly without vertical clipping across all UI scales (`0.5x..=2.0x`).
fn debugger_toolbar_height(window: &Window) -> Pixels {
    let rem = window.rem_size();
    (rem * 2.0).max(px(30.0)) + (rem * 0.75).max(px(12.0)) + px(1.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SignalTreeWidthTier {
    /// Wide pane: full module row (`instance : module`, `N probed`, `S sig · C inst`).
    #[default]
    Full,
    /// Medium-narrow pane: collapses secondary count summary (`S sig · C inst`).
    Compact,
    /// Narrow pane: collapses `: module_name` and count summary so rows stay crisp.
    Narrow,
}

impl SignalTreeWidthTier {
    fn from_rems(width_rems: f32) -> Self {
        if width_rems < 16.5 {
            Self::Narrow
        } else if width_rems < 21.0 {
            Self::Compact
        } else {
            Self::Full
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DebuggerViewTab {
    ProbeSetup,
    Capture,
}

struct ActiveDebuggerConnection {
    board: Board,
    device_index: usize,
    stop: Arc<AtomicBool>,
    commands: async_channel::Sender<DebuggerCommand>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PausedForLoad {
    pub(crate) board: Board,
    pub(crate) device_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CaptureRowKey {
    Signal(String),
    Bit { path: String, bit: u32 },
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
    config_error: Option<String>,
    clock_picker_open: bool,
    clock_picker_bounds: Rc<Cell<Bounds<Pixels>>>,
    clock_search_input: Entity<InputState>,
    clock_search_query: String,
    clock_picker_scroll: SmoothScrollHandle,
    signal_filter_input: Entity<InputState>,
    signal_filter: String,
    manual_probe_input: Entity<InputState>,
    manual_probe_expr: String,
    cached_hierarchy_rev: u64,
    cached_signal_tree: Option<SignalTreeNode>,
    cached_live_constraints: Option<CachedLiveConstraints>,
    expanded_tree_nodes: HashSet<String>,
    setup_split_state: Entity<ResizableState>,
    signal_tree_width_tier: Rc<Cell<SignalTreeWidthTier>>,
    signal_tree_scroll: SmoothScrollHandle,
    selected_probes_scroll: SmoothScrollHandle,
    pub(crate) setup_toolbar_scroll: SmoothScrollHandle,
    capture_toolbar_scroll: SmoothScrollHandle,

    // Capture + Embedded Waveform state
    #[cfg_attr(test, allow(dead_code))]
    window_handle: AnyWindowHandle,
    board_connections: Entity<BoardConnections>,
    board_connection: BoardConnectionState,
    connection: Option<ActiveDebuggerConnection>,
    auto_reconnect_on_load: bool,
    paused_for_load: Option<PausedForLoad>,
    reconnecting_after_load: bool,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) live_status: Option<CoreStatus>,
    /// Tracks an in-flight Arm (`Some(false)`) or Start Stream (`Some(true)`) request so
    /// the action button flips immediately to Cancel / Stop before the next status poll.
    pending_capture_mode: Option<bool>,
    pub(crate) last_error: Option<String>,
    last_capture_samples: Option<u64>,
    last_capture_dropped: u64,
    /// Real-time streaming link bandwidth utilization and drop telemetry from the worker thread.
    pub(crate) stream_telemetry: Option<StreamTelemetry>,
    /// Oscilloscope live-follow mode: rolls zoomed viewports smoothly with the live leading edge.
    pub(crate) live_follow: bool,
    show_more_options: bool,
    holdoff_input: Entity<InputState>,
    decim_input: Entity<InputState>,
    capture_split_state: Entity<ResizableState>,
    capture_scroll_y: f32,
    capture_max_scroll_y: Cell<f32>,
    capture_list_height: Rc<Cell<f32>>,
    pub(crate) selected_capture_row: Option<CaptureRowKey>,
    pub(crate) expanded_capture_signals: HashSet<String>,
    bit_children_cache: RefCell<ExpandedBitsCache>,
    pub(crate) waveform_viewport: Rc<RefCell<WaveformViewport>>,
    canvas_interaction: Rc<RefCell<DragPanInteraction>>,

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
        let clock_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search 1-bit design signals…"));
        let signal_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter project signals…"));
        let manual_probe_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Add expression (e.g. mem[0], pkt.hdr, bus[7:0])…")
        });
        let holdoff_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("0");
            state.set_value("0", window, cx);
            state
        });
        let decim_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("1");
            state.set_value("1", window, cx);
            state
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe_in(
            &clock_search_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.clock_search_query = input.read(cx).value().to_string();
                    cx.notify();
                }
            },
        ));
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
            &manual_probe_input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.manual_probe_expr = input.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    this.submit_manual_probe_expr(window, cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &holdoff_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Blur) {
                    if let Ok(val) = input.read(cx).value().trim().parse::<u16>() {
                        this.state.holdoff_count = val;
                    }
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &decim_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change | InputEvent::Blur) {
                    if let Ok(val) = input.read(cx).value().trim().parse::<u32>()
                        && val >= 1
                    {
                        this.state.decim_div = val - 1;
                    }
                    cx.notify();
                }
            },
        ));

        let board_connections = BoardConnections::global(cx);
        subscriptions.push(cx.observe(&board_connections, |panel, connections, cx| {
            let snapshot = connections.read(cx).snapshot().clone();
            panel.sync_connected_boards(&snapshot, cx);
        }));
        let initial_snapshot = board_connections.read(cx).snapshot().clone();

        let setup_split_state = cx.new(|_| ResizableState::default());
        let capture_split_state = cx.new(|_| ResizableState::default());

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
            config_error: None,
            clock_picker_open: false,
            clock_picker_bounds: Rc::new(Cell::new(Bounds::default())),
            clock_search_input,
            clock_search_query: String::new(),
            clock_picker_scroll: SmoothScrollHandle::default(),
            signal_filter_input,
            signal_filter: String::new(),
            manual_probe_input,
            manual_probe_expr: String::new(),
            cached_hierarchy_rev: u64::MAX,
            cached_signal_tree: None,
            cached_live_constraints: None,
            expanded_tree_nodes: HashSet::from([String::new()]),
            setup_split_state,
            signal_tree_width_tier: Rc::new(Cell::new(SignalTreeWidthTier::Full)),
            signal_tree_scroll: SmoothScrollHandle::default(),
            selected_probes_scroll: SmoothScrollHandle::default(),
            setup_toolbar_scroll: SmoothScrollHandle::default(),
            capture_toolbar_scroll: SmoothScrollHandle::default(),
            window_handle: window.window_handle(),
            board_connections,
            board_connection: BoardConnectionState::default(),
            connection: None,
            auto_reconnect_on_load: true,
            paused_for_load: None,
            reconnecting_after_load: false,
            live_status: None,
            pending_capture_mode: None,
            last_error: None,
            last_capture_samples: None,
            last_capture_dropped: 0,
            stream_telemetry: None,
            live_follow: false,
            show_more_options: false,
            holdoff_input,
            decim_input,
            capture_split_state,
            capture_scroll_y: 0.0,
            capture_max_scroll_y: Cell::new(0.0),
            capture_list_height: Rc::new(Cell::new(0.0)),
            selected_capture_row: None,
            expanded_capture_signals: HashSet::new(),
            bit_children_cache: RefCell::new(ExpandedBitsCache::default()),
            waveform_viewport: Rc::new(RefCell::new(WaveformViewport::default())),
            canvas_interaction: Rc::new(RefCell::new(DragPanInteraction::default())),
            _subscriptions: subscriptions,
        };
        panel.reload_for_current_project(window, cx);
        panel.sync_connected_boards(&initial_snapshot, cx);
        panel
    }

    #[cfg(test)]
    pub(crate) fn capture_scroll_y(&self) -> f32 {
        self.capture_scroll_y
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    fn notify_toolbar_enabled(&self, cx: &mut Context<Self>) {
        let enabled = self.config.enabled;
        self.shared.hardware_debugger_enabled.set(enabled);
        *self.shared.debugger_probe_paths.borrow_mut() = collect_debug_probe_paths(&self.config);
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.set_hardware_debugger_enabled(enabled, cx);
            });
        });
    }

    pub(crate) fn config_error(&self) -> Option<&str> {
        self.config_error.as_deref()
    }

    pub(crate) fn sync_external_debug_config(
        &mut self,
        config: DebugConfig,
        cx: &mut Context<Self>,
    ) {
        self.config = config;
        self.config_error = None;
        self.shared
            .hardware_debugger_enabled
            .set(self.config.enabled);
        *self.shared.debugger_probe_paths.borrow_mut() = collect_debug_probe_paths(&self.config);
        cx.notify();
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
        if let Some(conn) = self.connection.take() {
            conn.stop.store(true, Ordering::Relaxed);
        }
        self.paused_for_load = None;
        self.reconnecting_after_load = false;
        self.live_status = None;
        self.pending_capture_mode = None;
        self.clock_picker_open = false;
        self.clock_search_query.clear();
        self.clock_search_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.state = HardwareDebuggerState::default();
        self.cached_hierarchy_rev = u64::MAX;
        self.cached_signal_tree = None;
        self.cached_live_constraints = None;
        self.expanded_tree_nodes.clear();
        self.expanded_tree_nodes.insert(String::new());
        self.config_error = None;
        self.last_error = None;
        self.last_capture_samples = None;
        self.last_capture_dropped = 0;
        self.stream_telemetry = None;
        self.live_follow = false;
        self.canvas_interaction.borrow_mut().stop_momentum();
        self.capture_scroll_y = 0.0;
        self.selected_capture_row = None;
        self.expanded_capture_signals.clear();
        *self.bit_children_cache.borrow_mut() = ExpandedBitsCache::default();
        self.signal_filter.clear();
        self.signal_filter_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.holdoff_input.update(cx, |input, cx| {
            input.set_value("0", window, cx);
        });
        self.decim_input.update(cx, |input, cx| {
            input.set_value("1", window, cx);
        });
        *self.waveform_viewport.borrow_mut() = WaveformViewport::default();
        self.notify_tab_group(cx);

        if let Some((alp_path, _)) = self.current_project_info() {
            match DebugConfig::try_load_sidecar(&alp_path) {
                Ok(Some(cfg)) => {
                    self.config = cfg;
                }
                Ok(None) => {
                    self.config = DebugConfig::default();
                }
                Err(err) => {
                    self.config = DebugConfig::default();
                    self.config_error = Some(err);
                }
            }

            self.reload_manifest_from_build_dir();
            if self.state.manifest.is_some() || self.state.connected_info.is_some() {
                self.active_tab = DebuggerViewTab::Capture;
            } else {
                self.active_tab = DebuggerViewTab::ProbeSetup;
            }
        } else {
            self.config = DebugConfig::default();
        }
        self.refresh_project_signal_tree();
        self.notify_toolbar_enabled(cx);
        cx.notify();
    }

    pub(crate) fn on_build_finished(&mut self, cx: &mut Context<Self>) {
        self.reload_manifest_from_build_dir();
        if self.state.manifest.is_some() {
            self.config_error = None;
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

    fn default_clock_signal(&self) -> String {
        default_clock_signal_from_tree(self.cached_signal_tree.as_ref())
    }

    fn current_clock_signal(&self) -> String {
        self.config
            .domains
            .first()
            .map(|d| d.clock.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.default_clock_signal())
    }

    fn ensure_primary_domain(&mut self) -> &mut DebugProbeDomain {
        if self.config.domains.is_empty() {
            let clock = self.default_clock_signal();
            self.config.domains.push(DebugProbeDomain {
                clock,
                reset: None,
                clock_freq_hz: None,
                signals: Vec::new(),
            });
        }
        &mut self.config.domains[0]
    }

    fn current_reset_signal(&self) -> Option<String> {
        self.config
            .domains
            .first()
            .and_then(|d| d.reset.clone())
            .filter(|s| !s.trim().is_empty())
    }

    fn set_clock_signal(&mut self, clock: String, cx: &mut Context<Self>) {
        let domain = self.ensure_primary_domain();
        if domain.clock != clock {
            domain.clock = clock;
            domain.clock_freq_hz = None;
            self.save_debug_config(cx);
        }
    }

    fn set_reset_signal(&mut self, reset: Option<String>, cx: &mut Context<Self>) {
        let normalized = reset.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        let domain = self.ensure_primary_domain();
        if domain.reset != normalized {
            domain.reset = normalized;
            self.save_debug_config(cx);
        }
    }

    fn submit_manual_probe_expr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_project_info().is_none() {
            return;
        }
        let expr = self.manual_probe_expr.trim().to_owned();
        if expr.is_empty() {
            return;
        }
        if let Err(err) = validate_manual_probe_expr(&expr, self.cached_signal_tree.as_ref()) {
            self.config_error = Some(err);
            cx.notify();
            return;
        }
        self.config_error = None;
        self.add_probe_signal(expr, cx);
        self.manual_probe_expr.clear();
        self.manual_probe_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    fn save_debug_config(&mut self, cx: &mut Context<Self>) {
        let Some((alp_path, _)) = self.current_project_info() else {
            self.config_error = Some("Open a project to save debug configuration.".to_owned());
            cx.notify();
            return;
        };
        for domain in &mut self.config.domains {
            domain.clock_freq_hz = None;
        }
        match self.config.save_sidecar(&alp_path) {
            Ok(_) => {
                self.config_error = None;
            }
            Err(err) => {
                self.config_error = Some(format!("Failed to save debug.json: {err}"));
            }
        }
        self.notify_toolbar_enabled(cx);
        cx.notify();
    }

    fn add_probe_signal(&mut self, path: String, cx: &mut Context<Self>) {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return;
        }
        let domain = self.ensure_primary_domain();
        if domain.signals.iter().any(|s| s.path == trimmed) {
            return;
        }
        domain.signals.push(DebugProbeSignal {
            path: trimmed.to_owned(),
            width: None,
            radix: None,
            triggerable: true,
        });
        if !self.config.enabled {
            self.config.enabled = true;
        }
        self.save_debug_config(cx);
    }

    pub(super) fn toggle_probe_signal_triggerable(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(domain) = self.config.domains.first_mut()
            && let Some(sig) = domain.signals.get_mut(index)
        {
            sig.triggerable = !sig.triggerable;
            self.save_debug_config(cx);
        }
    }

    pub(super) fn set_all_probes_triggerable(&mut self, triggerable: bool, cx: &mut Context<Self>) {
        if let Some(domain) = self.config.domains.first_mut() {
            let mut changed = false;
            for sig in &mut domain.signals {
                if sig.triggerable != triggerable {
                    sig.triggerable = triggerable;
                    changed = true;
                }
            }
            if changed {
                self.save_debug_config(cx);
            }
        }
    }

    fn remove_probe_signal(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(domain) = self.config.domains.first_mut()
            && index < domain.signals.len()
        {
            domain.signals.remove(index);
            self.save_debug_config(cx);
        }
    }

    fn clear_all_probes(&mut self, cx: &mut Context<Self>) {
        if let Some(domain) = self.config.domains.first_mut()
            && !domain.signals.is_empty()
        {
            domain.signals.clear();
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
                self.last_error = Some(format!("Device scan failed: {error}"));
            } else if self
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with("Device scan failed:"))
            {
                self.last_error = None;
            }
        }
        cx.notify();
    }

    fn transport_mode_for_board(&self, board: Board) -> DebuggerTransportMode {
        match board.family() {
            FpgaFamily::Artix7 => DebuggerTransportMode::Jtag {
                tck_hz: DEFAULT_DEBUG_TCK_HZ as u32,
                chain: self
                    .state
                    .manifest
                    .as_ref()
                    .map_or(self.config.jtag_chain, |m| m.jtag_chain),
            },
            FpgaFamily::Ice40 => DebuggerTransportMode::Spi,
        }
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection.is_some() {
            return;
        }
        let Some((board, device_index)) = self.board_connection.selected() else {
            self.last_error = Some("No Alchitry board connected.".to_owned());
            cx.notify();
            return;
        };
        self.connect_with(board, device_index, window, cx);
    }

    fn connect_with(
        &mut self,
        board: Board,
        device_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload_manifest_from_build_dir();
        self.last_error = None;
        self.reconnecting_after_load = false;
        let mode = self.transport_mode_for_board(board);

        let stop = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();
        let streaming_frame_slot = Arc::new(StreamingFrameSlot::default());

        // Skip spawning real USB hardware threads under `cargo test` while keeping
        // the worker pipeline compiled and type-checked in all targets.
        if !cfg!(test) {
            let connections = self.board_connections.read(cx).handle();
            let worker_stop = stop.clone();
            let worker_frame_slot = streaming_frame_slot.clone();
            thread::Builder::new()
                .name("alchitry-hw-debugger".to_owned())
                .spawn(move || {
                    debugger_worker(
                        connections,
                        board,
                        device_index,
                        mode,
                        worker_stop,
                        worker_frame_slot,
                        cmd_rx,
                        evt_tx,
                    );
                })
                .expect("spawn hardware debugger worker");
        }

        self.connection = Some(ActiveDebuggerConnection {
            board,
            device_index,
            stop: stop.clone(),
            commands: cmd_tx,
        });
        self.state.status_message = format!("Connecting to {}…", board.name());
        self.active_tab = DebuggerViewTab::Capture;

        if !cfg!(test) {
            let task_stop = stop;
            let panel = cx.entity().downgrade();
            cx.spawn_in(window, async move |_, cx| {
                while let Ok(first) = evt_rx.recv().await {
                    let mut batch = vec![first];
                    while let Ok(next) = evt_rx.try_recv() {
                        Self::coalesce_worker_event(&mut batch, next);
                    }
                    let keep_going = panel.update_in(cx, |panel, window, cx| {
                        if task_stop.load(Ordering::Relaxed) {
                            return false;
                        }
                        panel.apply_worker_event_batch(batch, &streaming_frame_slot, window, cx);
                        true
                    });
                    if !matches!(keep_going, Ok(true)) {
                        break;
                    }
                }
                // B19: If the worker channel closed unexpectedly before sending `Closed`,
                // tear down the connected UI state so the panel never stays stuck connected.
                if !task_stop.load(Ordering::Relaxed) {
                    let _ = panel.update_in(cx, |panel, window, cx| {
                        if !task_stop.load(Ordering::Relaxed) && panel.connection.is_some() {
                            panel.handle_worker_event(DebuggerEvent::Closed, window, cx);
                        }
                    });
                }
            })
            .detach();
        }
        cx.notify();
    }

    pub(crate) fn coalesce_worker_event(batch: &mut Vec<DebuggerEvent>, next: DebuggerEvent) {
        match (batch.last(), &next) {
            (Some(DebuggerEvent::StreamFrameReady), DebuggerEvent::StreamFrameReady)
            | (Some(DebuggerEvent::Telemetry(_)), DebuggerEvent::Telemetry(_))
            | (Some(DebuggerEvent::Status(_)), DebuggerEvent::Status(_)) => {
                if let Some(last) = batch.last_mut() {
                    *last = next;
                }
            }
            _ => batch.push(next),
        }
    }

    pub(crate) fn apply_worker_event_batch(
        &mut self,
        batch: Vec<DebuggerEvent>,
        streaming_frame_slot: &StreamingFrameSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut applied_any = false;
        for event in batch {
            match event {
                DebuggerEvent::StreamFrameReady => {
                    if let Some(frame) = streaming_frame_slot.take() {
                        self.apply_streaming_frame_inner(frame);
                        applied_any = true;
                    }
                }
                other => {
                    self.handle_worker_event_inner(other, window, cx);
                    applied_any = true;
                }
            }
        }
        if applied_any {
            cx.notify();
        }
        applied_any
    }

    pub(crate) fn disconnect(&mut self, reason: Option<&str>, cx: &mut Context<Self>) {
        if let Some(conn) = self.connection.take() {
            conn.stop.store(true, Ordering::Relaxed);
        }
        self.reconnecting_after_load = false;
        self.live_status = None;
        self.pending_capture_mode = None;
        self.stream_telemetry = None;
        self.live_follow = false;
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
            });
            self.live_status = None;
            self.pending_capture_mode = None;
            self.live_follow = false;
            self.state
                .disconnect(Some("Paused while loading bitstream…"));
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

        #[cfg(not(test))]
        {
            let window_handle = self.window_handle;
            self.reconnecting_after_load = true;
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
                // Update the window BEFORE updating `panel` so `connect_with` runs
                // inside a single non-reentrant `panel.update` borrow.
                let _ = window_handle.update(cx, |_, window, cx| {
                    let _ = panel.update(cx, |panel, cx| {
                        panel.finish_reconnect_after_load(paused, &snapshot, window, cx);
                    });
                });
            })
            .detach();
        }

        #[cfg(test)]
        {
            self.state.status_message = "Reconnected".to_owned();
            cx.notify();
        }
    }

    pub(crate) fn finish_reconnect_after_load(
        &mut self,
        paused: PausedForLoad,
        snapshot: &BoardSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection.is_some()
            || !self.auto_reconnect_on_load
            || self.paused_for_load.is_some()
        {
            self.reconnecting_after_load = false;
            cx.notify();
            return;
        }
        if let Some(error) = &snapshot.last_error {
            self.reconnecting_after_load = false;
            self.last_error = Some(format!("Reconnect failed: {error}"));
            self.notify_tab_group(cx);
            cx.notify();
            return;
        }
        let target = (paused.board, paused.device_index);
        let target_present = snapshot.has_board_at(paused.board, paused.device_index);
        self.board_connection.apply_snapshot(snapshot);
        if target_present {
            self.board_connection.select(Some(target));
            self.connect_with(paused.board, paused.device_index, window, cx);
        } else {
            self.reconnecting_after_load = false;
            self.last_error = Some(format!(
                "Reconnect failed: {} · {} is no longer available",
                paused.board.name(),
                paused.device_index + 1
            ));
            self.notify_tab_group(cx);
            cx.notify();
        }
    }

    fn toggle_auto_reconnect(&mut self, cx: &mut Context<Self>) {
        self.auto_reconnect_on_load = !self.auto_reconnect_on_load;
        if !self.auto_reconnect_on_load {
            self.reconnecting_after_load = false;
            if self.paused_for_load.take().is_some() {
                self.state.status_message = "Disconnected".to_owned();
            }
        }
        cx.notify();
    }

    /// Syncs the embedded waveform viewport after a new decoded capture arrives.
    pub(crate) fn sync_viewport_for_capture(&mut self, streaming_update: bool, had_waveform: bool) {
        let Some(wave) = self.state.last_waveform.clone() else {
            return;
        };
        let mut vp = self.waveform_viewport.borrow_mut();
        let (_, prev_end, _) = vp.time_bounds();
        let was_showing_full_span = vp.is_showing_full_span();

        let new_start = wave.start_time_ps;
        let new_end = wave.end_time_ps.max(new_start.saturating_add(1));
        vp.start_time_ps = new_start;
        vp.end_time_ps = new_end;

        if !streaming_update || !had_waveform || vp.view_end_ps <= vp.view_start_ps {
            self.canvas_interaction.borrow_mut().stop_momentum();
            vp.fit_to_duration();
            vp.ref_cursor_ps = None;
            vp.hover_ps = None;
            vp.cursor_ps = wave
                .trigger_marker
                .as_ref()
                .map(|m| m.time_ps)
                .or(Some(new_start));
        } else if was_showing_full_span {
            // Live streaming auto-follows the growing trace while the user is
            // viewing the full timeline.
            vp.fit_to_duration();
        } else if self.live_follow && (new_end as f64) > prev_end {
            // Oscilloscope roll mode: keep the user's chosen timebase span pinned
            // to the live leading edge as new samples stream in.
            let span = vp.visible_span_ps();
            vp.roll_to_end(span);
        } else {
            vp.clamp_to_bounds();
        }
    }

    fn apply_streaming_frame_inner(&mut self, frame: StreamingFrame) {
        // B18: Only clear `last_error` when starting a fresh capture/first frame, so
        // command errors (e.g., failed ForceTrigger) aren't wiped within 7 ms by live frames.
        if !frame.streaming_update {
            self.last_error = None;
        }
        if !frame.streaming_update || frame.status.state != CaptureState::Streaming {
            self.pending_capture_mode = None;
        }
        self.live_status = Some(frame.status);
        if let Some(telemetry) = frame.telemetry {
            self.stream_telemetry = Some(telemetry);
        }
        self.last_capture_samples = Some(frame.captured_samples);
        self.last_capture_dropped = frame.dropped_cycles;
        let had_waveform = self.state.last_waveform.is_some();
        self.state.apply_prebuilt_waveform(
            frame.waveform,
            frame.cycle_mode,
            frame.captured_samples,
            frame.dropped_cycles,
        );
        self.sync_viewport_for_capture(frame.streaming_update, had_waveform);
    }

    #[cfg(test)]
    pub(crate) fn apply_streaming_frame(&mut self, frame: StreamingFrame, cx: &mut Context<Self>) {
        self.apply_streaming_frame_inner(frame);
        cx.notify();
    }

    fn snap_viewport_to_live_edge(&mut self) {
        let Some(wave) = self.state.last_waveform.as_ref() else {
            return;
        };
        let mut vp = self.waveform_viewport.borrow_mut();
        vp.start_time_ps = wave.start_time_ps;
        vp.end_time_ps = wave.end_time_ps.max(wave.start_time_ps.saturating_add(1));
        let (_, _, total) = vp.time_bounds();
        let span = vp.visible_span_ps();
        if span >= total * VIEWPORT_FULL_SPAN_END_TOL {
            vp.fit_to_duration();
        } else {
            vp.roll_to_end(span);
        }
    }

    fn handle_worker_event_inner(
        &mut self,
        event: DebuggerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DebuggerEvent::Connected { info, status } => {
                self.last_error = None;
                let manifest = self.state.manifest.clone().or_else(|| {
                    self.current_build_dir()
                        .and_then(|dir| load_debug_manifest(&dir).ok())
                });
                self.state.attach(info, manifest);
                if !self.state.supports_holdoff() {
                    self.holdoff_input.update(cx, |input, cx| {
                        input.set_value("0", window, cx);
                    });
                }
                if !self.state.supports_decimation() {
                    self.decim_input.update(cx, |input, cx| {
                        input.set_value("1", window, cx);
                    });
                }
                self.live_status = Some(status);
                self.notify_tab_group(cx);
            }
            DebuggerEvent::Status(status) => {
                if !matches!(
                    status.state,
                    CaptureState::Armed | CaptureState::PostTrigger | CaptureState::Streaming
                ) {
                    self.pending_capture_mode = None;
                }
                self.live_status = Some(status);
            }
            DebuggerEvent::Telemetry(telemetry) => {
                self.stream_telemetry = Some(telemetry);
            }
            DebuggerEvent::StreamFrameReady => {
                // Handled in `apply_worker_event_batch` via `StreamingFrameSlot::take()`.
            }
            DebuggerEvent::CaptureReady(frame) => {
                self.apply_streaming_frame_inner(frame);
            }
            DebuggerEvent::Error(err) => {
                self.pending_capture_mode = None;
                self.last_error = Some(err.clone());
                self.state.status_message = format!("Error: {err}");
            }
            DebuggerEvent::Closed => {
                self.connection = None;
                self.live_status = None;
                self.pending_capture_mode = None;
                self.live_follow = false;
                if self.state.connected_info.is_some() {
                    self.state.disconnect(Some("Board connection closed."));
                }
                self.notify_tab_group(cx);
            }
        }
    }

    fn handle_worker_event(
        &mut self,
        event: DebuggerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_worker_event_inner(event, window, cx);
        cx.notify();
    }

    pub(crate) fn reset_capture_session_state(&mut self) {
        self.last_error = None;
        self.last_capture_dropped = 0;
        self.live_status = None;
        self.stream_telemetry = None;
        self.live_follow = self.state.streaming_mode && self.state.supports_streaming();
    }

    fn arm_capture(&mut self, cx: &mut Context<Self>) {
        let Some(conn) = &self.connection else {
            return;
        };
        let stream_mode = self.state.streaming_mode && self.state.supports_streaming();
        let req = ArmCaptureRequest {
            enable_mask: self.state.build_enable_mask(),
            trigger_rules: self.state.build_trigger_rules(),
            post_trigger_words: self.state.post_trigger_words(),
            holdoff_count: if self.state.supports_holdoff() {
                self.state.holdoff_count
            } else {
                0
            },
            decim_div: if self.state.supports_decimation() {
                self.state.decim_div
            } else {
                0
            },
            rle_enabled: self.state.rle_enabled && self.state.supports_rle(),
            stream_mode,
            signal_specs: self.state.build_hardware_signal_specs(),
            clock_period_ps: self.state.sample_period_ps(),
            cycle_mode: self.state.is_cycle_mode(),
        };
        let _ = conn.commands.try_send(DebuggerCommand::ArmCapture(req));
        self.reset_capture_session_state();
        self.pending_capture_mode = Some(stream_mode);
        self.state.status_message = if stream_mode {
            "Streaming".to_owned()
        } else {
            "Armed — waiting for trigger".to_owned()
        };
        cx.notify();
    }

    fn force_trigger(&mut self, cx: &mut Context<Self>) {
        if let Some(conn) = &self.connection {
            let _ = conn.commands.try_send(DebuggerCommand::ForceTrigger);
            self.state.status_message = "Trigger forced".to_owned();
            cx.notify();
        }
    }

    fn stop_capture(&mut self, cx: &mut Context<Self>) {
        self.pending_capture_mode = None;
        if let Some(conn) = &self.connection {
            let _ = conn.commands.try_send(DebuggerCommand::Stop);
            self.state.status_message = "Stopped".to_owned();
            cx.notify();
        }
    }

    fn jump_edge(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.state.last_waveform.is_none() {
            return;
        }
        let key = self.selected_capture_row.clone().or_else(|| {
            self.state
                .rows
                .iter()
                .find(|r| !self.state.supports_signal_masking() || r.enabled)
                .map(|r| CaptureRowKey::Signal(r.lucid_path.clone()))
        });
        let Some(key) = key else {
            return;
        };
        let mut vp = self.waveform_viewport.borrow_mut();
        let cur = vp.inspect_time_ps();
        let target = match key {
            CaptureRowKey::Signal(path) => self.state.wave_signal(&path).and_then(|sig| {
                if forward {
                    sig.next_edge(cur)
                } else {
                    sig.prev_edge(cur)
                }
            }),
            CaptureRowKey::Bit { path, bit } => self.state.wave_signal(&path).and_then(|parent| {
                if forward {
                    parent.next_bit_edge(cur, bit)
                } else {
                    parent.prev_bit_edge(cur, bit)
                }
            }),
        };
        if let Some(ts) = target {
            self.live_follow = false;
            self.canvas_interaction.borrow_mut().stop_momentum();
            vp.jump_to_time(ts);
            drop(vp);
            cx.notify();
        }
    }

    fn jump_to_trigger(&mut self, cx: &mut Context<Self>) {
        let Some(trig_ps) = self
            .state
            .last_waveform
            .as_ref()
            .and_then(|w| w.trigger_marker.as_ref())
            .map(|m| m.time_ps)
        else {
            return;
        };
        self.live_follow = false;
        self.canvas_interaction.borrow_mut().stop_momentum();
        self.waveform_viewport.borrow_mut().jump_to_time(trig_ps);
        cx.notify();
    }

    /// Shared leading controls on the left of the unified main toolbar:
    /// the `Include in Build` toggle button followed by the `Probe Setup / Capture`
    /// segmented slider and a vertical divider. Keeping these outside the
    /// tab-specific scroll container ensures identical position and continuous
    /// slider animation across both tabs.
    fn render_toolbar_leading_controls(
        &self,
        has_project: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let include_btn = toggle_button(
            "dbg-include-in-build",
            "Include in Build",
            self.config.enabled,
            cx,
        )
        .flex_shrink_0()
        .disabled_flat(!has_project)
        .tooltip("Include hardware debugger in project builds")
        .on_click(cx.listener(|this, _, _, cx| {
            this.config.enabled = !this.config.enabled;
            this.save_debug_config(cx);
        }));

        let panel_for_tabs = cx.weak_entity();
        let tab_slider = MultiSlider::new(
            "dbg-tab-slider",
            vec![
                MultiSliderOption::new(DebuggerViewTab::ProbeSetup, "Probe Setup", "dbg-tab-setup"),
                MultiSliderOption::new(DebuggerViewTab::Capture, "Capture", "dbg-tab-capture"),
            ],
            self.active_tab,
            move |target, _window, cx| {
                let _ = panel_for_tabs.update(cx, |this, cx| {
                    if this.active_tab != target {
                        this.active_tab = target;
                        this.clock_picker_open = false;
                        cx.notify();
                    }
                });
            },
        )
        .render(window, cx);

        div()
            .id("dbg-toolbar-leading")
            .flex_none()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_1p5()
            .pl_2()
            .pr_1p5()
            .child(include_btn)
            .child(tab_slider)
            .child(div().w(px(1.)).h(px(20.)).flex_none().bg(border))
            .into_any_element()
    }
}

impl Render for HardwareDebuggerPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let body = match self.active_tab {
            DebuggerViewTab::ProbeSetup => self.render_probe_setup_view(window, cx),
            DebuggerViewTab::Capture => self.render_capture_view(window, cx),
        };
        let clock_popover = self.render_clock_picker_popover(window, cx);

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
            .child(body)
            .children(clock_popover)
    }
}
