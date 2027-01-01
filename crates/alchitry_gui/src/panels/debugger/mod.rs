//! Hardware Debugger dock panel for configuring probes (`debug.json`),
//! triggers, live RAM depth reclamation, and embedded waveform captures on
//! connected Alchitry boards.

pub(crate) mod canvas;
pub(crate) mod state;
pub(crate) mod worker;

#[cfg(not(test))]
use std::time::Duration;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::{
    TimingSummary, load_debug_manifest, resolve_clock_freq_from_constraints,
    resolve_clock_freq_from_timing,
};
use alchitry_diagnostics::FileId;
use alchitry_interface::debugger::{
    CaptureState, CoreStatus, DEFAULT_DEBUG_TCK_HZ, DebugProfile, TriggerRule,
};
use alchitry_project::{
    DebugConfig, DebugProbeDomain, DebugProbeSignal, DebugProfileChoice, DesignHierarchy,
    HierarchyNode, Language, ResolvedDebugProfile,
    constraints::{
        ConstraintFile, ConstraintSet, NativeClockConstraint, PortDirection, TopPorts, check_acf,
        parse_native_clock_constraints,
    },
};
use alchitry_waveform::{MAX_EXPANDABLE_BIT_CHILDREN, ValueRadix, format_time_ps};
use gpui_kit::{
    base::{Disableable as _, StyledExt as _, TestSupportExt as _},
    component::{
        ActiveTheme, Icon, IconName, Selectable as _, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{InputEvent, InputState},
        menu::PopupMenuItem,
        resizable::{ResizableState, h_resizable, resizable_panel},
        scroll::{ScrollableElement, ScrollbarAxis},
    },
    prelude::FluentBuilder as _,
    *,
};

use canvas::{
    DEBUGGER_ROW_HEIGHT_PX, DEBUGGER_RULER_HEIGHT_PX, DebuggerCanvasRow, DebuggerWaveformCanvas,
};
pub(crate) use state::HardwareDebuggerState;
use worker::{
    ArmCaptureRequest, DebuggerCommand, DebuggerEvent, DebuggerTransportMode, StreamTelemetry,
    StreamingFrame, StreamingFrameSlot, debugger_worker, format_bandwidth_bps,
};

use crate::{
    panels::simulation::state::{ExpandedBitsCache, VIEWPORT_FULL_SPAN_END_TOL, WaveformViewport},
    services::board_connections::{BoardConnections, BoardSnapshot},
    ui::{
        BoardConnectionControls, BoardConnectionState, BoundsObserver, LabsButtonExt,
        LabsCheckbox as Checkbox, LabsDropdownMenu, MultiSlider, MultiSliderOption,
        SmoothScrollExt, SmoothScrollHandle, compact_toggle_button, danger_button, dropdown_button,
        fading_tab_close_button, ghost_button, icon_button, labs_tooltip, multi_slider,
        popup_shadow, primary_button, sash_handle_appearance, secondary_button, tab_close_button,
        text_input, toggle_button, waveform_graph::DragPanInteraction,
    },
    workspace::{BuildState, SharedWorkspace, WorkspaceShell, actions::BuildProject},
};

const RAM_DEPTH_OPTIONS: &[u32] = &[256, 512, 1024, 2048, 4096, 8192, 16384, 32768];
const PRE_TRIGGER_PRESETS: &[u8] = &[0, 25, 50, 75, 90];
const MAX_HIERARCHY_DEPTH: usize = 32;
const FULL_CAPTURE_WARN_BITS: u32 = 128;
const BW_DANGER_PCT: f32 = 88.0;
const BW_WARN_PCT: f32 = 65.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropState {
    Clean,
    Dropping {
        dropped_cycles: u32,
        seq_gaps: u32,
    },
    Dropped {
        dropped_cycles: u32,
        overflow_seen: bool,
        seq_gaps: u32,
    },
    LinkError {
        seq_gaps: u32,
    },
}

/// Shared single-row height for the Probe Setup and Capture main toolbars.
/// Scales with `window.rem_size()` so medium-sized `BoardConnectionControls`
/// (`2rem` tall + drop shadow) and the fixed-px `30px` `MultiSlider` fit
/// cleanly without vertical clipping across all UI scales (`0.5x..=2.0x`).
fn debugger_toolbar_height(window: &Window) -> Pixels {
    let rem = window.rem_size();
    (rem * 2.0).max(px(30.0)) + (rem * 0.75).max(px(12.0)) + px(1.0)
}

const RADIX_CHOICES: &[(ValueRadix, &str)] = &[
    (ValueRadix::Hex, "Hex"),
    (ValueRadix::UnsignedDec, "Dec"),
    (ValueRadix::Binary, "Bin"),
    (ValueRadix::Ascii, "ASCII"),
];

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

#[derive(Clone, Debug, PartialEq, Eq)]
struct SignalTreeLeaf {
    local_name: String,
    full_path: String,
    kind_label: &'static str,
    width_hint: Option<String>,
    width_bits: Option<u32>,
    unsupported_reason: Option<&'static str>,
}

#[derive(Clone, Debug)]
struct SignalTreeNode {
    node_id: String,
    instance_label: String,
    module_name: String,
    unsupported_reason: Option<&'static str>,
    signals: Vec<SignalTreeLeaf>,
    children: Vec<SignalTreeNode>,
}

#[derive(Clone, Debug)]
struct ClockCandidate {
    full_path: String,
    kind_label: &'static str,
    likely_clock: bool,
}

#[derive(Clone, Debug)]
struct ResetCandidate {
    full_path: String,
    kind_label: &'static str,
    likely_reset: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedLiveConstraintsKey {
    generation: u64,
    top_ports_revision: u64,
    board: Option<Board>,
    acf_revisions: Vec<(FileId, u64)>,
    native_revisions: Vec<(FileId, u64)>,
}

struct CachedLiveConstraints {
    key: CachedLiveConstraintsKey,
    constraints: Rc<Option<ConstraintSet>>,
    native_clocks: Rc<Vec<NativeClockConstraint>>,
    top_ports: Rc<Option<TopPorts>>,
    has_native_constraint_files: bool,
}

type LiveConstraints = (
    Rc<Option<ConstraintSet>>,
    Rc<Vec<NativeClockConstraint>>,
    Rc<Option<TopPorts>>,
    bool,
);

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
    last_capture_dropped: u32,
    /// Real-time streaming link bandwidth utilization and drop telemetry from the worker thread.
    pub(crate) stream_telemetry: Option<StreamTelemetry>,
    /// Oscilloscope live-follow mode: rolls zoomed viewports smoothly with the live leading edge.
    pub(crate) live_follow: bool,
    show_more_options: bool,
    holdoff_input: Entity<InputState>,
    decim_input: Entity<InputState>,
    capture_split_state: Entity<ResizableState>,
    capture_scroll_y: f32,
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
        _window: &mut Window,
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
        self.live_follow = self.state.streaming_mode;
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
            signal_specs: self.state.build_hardware_signal_specs(),
            clock_period_ps: self.state.sample_period_ps(),
            cycle_mode: self.state.is_cycle_mode(),
        };
        let _ = conn.commands.try_send(DebuggerCommand::ArmCapture(req));
        self.reset_capture_session_state();
        self.pending_capture_mode = Some(self.state.streaming_mode);
        self.state.status_message = if self.state.streaming_mode {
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

    fn live_constraints(&mut self) -> LiveConstraints {
        let generation = self.shared.generation.get();
        let (board, top_ports_revision) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                self.cached_live_constraints = None;
                return (Rc::new(None), Rc::new(Vec::new()), Rc::new(None), false);
            };
            (session.info.board, session.analysis.top_ports_revision())
        };
        let (acf_revisions, native_revisions, has_native_constraint_files) = {
            let docs = self.shared.documents.borrow();
            let mut acf_revisions = Vec::new();
            let mut native_revisions = Vec::new();
            for doc in docs.iter() {
                match doc.language {
                    Language::Acf => acf_revisions.push((doc.id, doc.revision)),
                    Language::NativeConstraint(_) => {
                        native_revisions.push((doc.id, doc.revision));
                    }
                    _ => {}
                }
            }
            let has_native = !native_revisions.is_empty();
            (acf_revisions, native_revisions, has_native)
        };
        let key = CachedLiveConstraintsKey {
            generation,
            top_ports_revision,
            board,
            acf_revisions,
            native_revisions,
        };
        if let Some(cached) = &self.cached_live_constraints
            && cached.key == key
        {
            return (
                cached.constraints.clone(),
                cached.native_clocks.clone(),
                cached.top_ports.clone(),
                cached.has_native_constraint_files,
            );
        }
        let top_ports = {
            let session = self.shared.session.borrow();
            session
                .as_ref()
                .and_then(|session| session.analysis.top_ports())
        };
        let (files, mut native_clocks): (Vec<ConstraintFile>, Vec<NativeClockConstraint>) = {
            let docs = self.shared.documents.borrow();
            let mut acf_files = Vec::new();
            let mut clocks = Vec::new();
            for doc in docs.iter() {
                match doc.language {
                    Language::Acf => acf_files.push(ConstraintFile {
                        file: doc.id,
                        path: doc.path.clone(),
                        text: doc.text.clone(),
                        library: doc.read_only,
                    }),
                    Language::NativeConstraint(format) => {
                        let is_clock_format = matches!(
                            format,
                            alchitry_project::constraints::ConstraintFormat::Xdc
                                | alchitry_project::constraints::ConstraintFormat::Sdc
                        );
                        let supports_board =
                            board.is_none_or(|b| format.supports_family(b.family()));
                        if is_clock_format && supports_board {
                            clocks.extend(parse_native_clock_constraints(&doc.text));
                        }
                    }
                    _ => {}
                }
            }
            (acf_files, clocks)
        };
        let set = if files.is_empty() {
            None
        } else {
            let (set, _) = check_acf(&files, board, top_ports.as_ref());
            for block in &set.native {
                native_clocks.extend(parse_native_clock_constraints(&block.text));
            }
            Some(set)
        };
        let constraints = Rc::new(set);
        let native_clocks = Rc::new(native_clocks);
        let top_ports = Rc::new(top_ports);
        self.cached_live_constraints = Some(CachedLiveConstraints {
            key,
            constraints: constraints.clone(),
            native_clocks: native_clocks.clone(),
            top_ports: top_ports.clone(),
            has_native_constraint_files,
        });
        (
            constraints,
            native_clocks,
            top_ports,
            has_native_constraint_files,
        )
    }

    fn resolve_clock_freq_hz(&mut self, clock_signal: &str) -> Option<u64> {
        let (constraints, native_clocks, top_ports, has_native_constraint_files) =
            self.live_constraints();
        let last_build = self.shared.last_build.borrow();
        let timing = build_timing_summary(last_build.as_ref());
        resolve_selected_clock_freq_hz(
            clock_signal,
            constraints.as_ref().as_ref(),
            native_clocks.as_slice(),
            top_ports.as_ref().as_ref(),
            has_native_constraint_files,
            timing,
        )
    }

    fn render_clock_picker_popover(
        &mut self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.clock_picker_open || self.active_tab != DebuggerViewTab::ProbeSetup {
            return None;
        }
        let theme = cx.theme().clone();
        let trigger = self.clock_picker_bounds.get();
        let current_clock = self.current_clock_signal();
        let (live_constraints, native_clocks, top_ports, has_native_constraint_files) =
            self.live_constraints();
        let last_build = self.shared.last_build.borrow();
        let build_timing = build_timing_summary(last_build.as_ref());
        let query = self.clock_search_query.trim().to_ascii_lowercase();
        let clock_candidates = self
            .cached_signal_tree
            .as_ref()
            .map(collect_clock_candidates)
            .unwrap_or_default();
        let filtered: Vec<&ClockCandidate> = clock_candidates
            .iter()
            .filter(|c| query.is_empty() || c.full_path.to_ascii_lowercase().contains(&query))
            .collect();
        let detected: Vec<&ClockCandidate> = filtered
            .iter()
            .copied()
            .filter(|c| c.likely_clock)
            .collect();
        let others: Vec<&ClockCandidate> = filtered
            .iter()
            .copied()
            .filter(|c| !c.likely_clock)
            .collect();

        let hover_bg = theme.muted.alpha(0.45);
        let mut list = div().flex().flex_col().gap_0p5().p_1().w_full();
        let mut opt_idx = 0usize;

        for (title, items) in [
            ("Detected Clocks", &detected),
            ("Other 1-bit Design Signals", &others),
        ] {
            if items.is_empty() {
                continue;
            }
            list = list.child(
                div()
                    .px_2()
                    .pt_1p5()
                    .pb_0p5()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child(title),
            );
            for cand in items {
                let idx = opt_idx;
                opt_idx += 1;
                let active = cand.full_path == current_clock;
                let path = cand.full_path.clone();
                let kind_label = cand.kind_label;
                let cand_freq = resolve_selected_clock_freq_hz(
                    &cand.full_path,
                    live_constraints.as_ref().as_ref(),
                    native_clocks.as_slice(),
                    top_ports.as_ref().as_ref(),
                    has_native_constraint_files,
                    build_timing,
                );
                let row_tooltip = match cand_freq {
                    Some(hz) => format!("{} ({})", cand.full_path, format_clock_freq_hz(hz)),
                    None => format!(
                        "{} — timing unknown (not constrained in .acf/.xdc/.sdc or last build timing report)",
                        cand.full_path
                    ),
                };
                let timing_badge: AnyElement = match cand_freq {
                    Some(hz) => div()
                        .id(("dbg-clock-option-freq", idx))
                        .test_support()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .bg(theme.muted.alpha(0.45))
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(theme.muted_foreground)
                        .child(format_clock_freq_hz(hz))
                        .into_any_element(),
                    None => div()
                        .id(("dbg-clock-option-unknown", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(theme.warning),
                        )
                        .into_any_element(),
                };
                list = list.child(
                    div()
                        .id(("dbg-clock-option", idx))
                        .test_support()
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .tooltip(move |window, cx| labs_tooltip(row_tooltip.clone(), window, cx))
                        .when(active, |el| {
                            el.bg(theme.primary.alpha(0.16))
                                .text_color(theme.primary)
                                .font_semibold()
                        })
                        .when(!active, |el| {
                            el.text_color(theme.popover_foreground)
                                .hover(move |row| row.bg(hover_bg))
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_clock_signal(path.clone(), cx);
                            this.clock_picker_open = false;
                            cx.notify();
                        }))
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .min_w_0()
                                .truncate()
                                .child(cand.full_path.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(timing_badge)
                                .child(
                                    div()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded_sm()
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .flex_shrink_0()
                                        .child(kind_label),
                                ),
                        ),
                );
            }
        }
        drop(last_build);

        if opt_idx == 0 {
            list = list.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No matching 1-bit signals"),
            );
        }

        let card = div()
            .id("dbg-clock-popover")
            .test_support()
            .w(px(320.))
            .occlude()
            .flex()
            .flex_col()
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .shadow(popup_shadow(theme.is_dark()))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                if !trigger.contains(&event.position) {
                    this.clock_picker_open = false;
                    cx.notify();
                }
            }))
            .child(
                div()
                    .p_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(text_input(&self.clock_search_input).id("dbg-clock-search")),
            )
            .child(
                div()
                    .relative()
                    .max_h(px(240.))
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-clock-options-scroll")
                            .max_h(px(240.))
                            .w_full()
                            .overflow_y_scroll()
                            .child(list)
                            .smooth_scroll(&self.clock_picker_scroll),
                    )
                    .vertical_scrollbar(self.clock_picker_scroll.scroll_handle()),
            );

        Some(
            deferred(
                anchored()
                    .attach(trigger, Anchor::BottomLeft)
                    .anchor(Anchor::TopLeft)
                    .child(div().pt_1().child(card)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn render_probe_setup_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.refresh_project_signal_tree();
        let theme = cx.theme().clone();
        let project_info = self.current_project_info();
        let project_board = project_info.as_ref().and_then(|(_, b)| *b);
        let resolved_profile = project_board
            .map(|b| self.config.profile.resolve_for_board(b))
            .unwrap_or_else(|| match self.config.profile {
                DebugProfileChoice::Simple => ResolvedDebugProfile::Simple,
                DebugProfileChoice::Full => ResolvedDebugProfile::Full,
                DebugProfileChoice::Auto | DebugProfileChoice::Balanced => {
                    ResolvedDebugProfile::Balanced
                }
            });
        let auto_profile_for_board = project_board
            .map(|b| DebugProfileChoice::Auto.resolve_for_board(b))
            .unwrap_or(ResolvedDebugProfile::Balanced);
        let max_bits = profile_max_probe_bits(resolved_profile);

        // Build width lookup from design hierarchy so Selected Probes shows resolved bit widths.
        let mut width_map: HashMap<String, u32> = HashMap::new();
        if let Some(root) = self.cached_signal_tree.as_ref() {
            collect_signal_widths(root, &mut width_map);
        }

        let selected_signals: Vec<DebugProbeSignal> = self
            .config
            .domains
            .first()
            .map(|d| d.signals.clone())
            .unwrap_or_default();
        let selected_paths: HashSet<String> =
            selected_signals.iter().map(|s| s.path.clone()).collect();

        let mut has_unknown_width = false;
        let total_selected_bits: u32 = selected_signals
            .iter()
            .map(
                |sig| match sig.width.or_else(|| width_map.get(&sig.path).copied()) {
                    Some(w) => w,
                    None => {
                        has_unknown_width = true;
                        0
                    }
                },
            )
            .sum();
        let exceeds_cap = total_selected_bits > max_bits;
        let full_capture_warn = resolved_profile == ResolvedDebugProfile::Full
            && !exceeds_cap
            && total_selected_bits > FULL_CAPTURE_WARN_BITS;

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

        // 1. Rich searchable Clock picker button (popover anchored below)
        let current_clock = self.current_clock_signal();
        let selected_clock_freq_hz = if project_info.is_some() && !current_clock.is_empty() {
            self.resolve_clock_freq_hz(&current_clock)
        } else {
            None
        };
        let clock_timing_unknown =
            project_info.is_some() && !current_clock.is_empty() && selected_clock_freq_hz.is_none();
        let clock_label = if current_clock.is_empty() {
            "Select clock…".to_owned()
        } else {
            format!("Clk: {current_clock}")
        };
        let clock_tooltip = match selected_clock_freq_hz {
            Some(hz) => format!(
                "Capture clock: {current_clock} ({}) — click to select from 1-bit design signals",
                format_clock_freq_hz(hz)
            ),
            None if clock_timing_unknown => format!(
                "Capture clock: {current_clock} (timing unknown) — constrain in .acf/.xdc/.sdc or build to detect PLL/generated clocks"
            ),
            None => "Select capture clock from 1-bit signals in the design".to_owned(),
        };
        let clock_disabled = project_info.is_none();
        let clock_bounds = self.clock_picker_bounds.clone();
        let clock_picker = div()
            .relative()
            .flex_shrink_0()
            .child(BoundsObserver::new(move |bounds| {
                clock_bounds.set(bounds);
            }))
            .child(
                dropdown_button("dbg-clock-picker", clock_label, cx)
                    .flex_shrink_0()
                    .when(clock_timing_unknown, |btn| {
                        btn.icon(Icon::new(IconName::TriangleAlert).text_color(theme.warning))
                    })
                    .selected(self.clock_picker_open)
                    .disabled_flat(clock_disabled)
                    .tooltip(clock_tooltip)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.clock_picker_open = !this.clock_picker_open;
                        if this.clock_picker_open {
                            this.clock_search_query.clear();
                            this.clock_search_input.update(cx, |input, cx| {
                                input.set_value("", window, cx);
                            });
                            let handle = this.clock_search_input.read(cx).focus_handle(cx);
                            window.focus(&handle, cx);
                        }
                        cx.notify();
                    })),
            );

        // 2. Optional Reset signal selector dropdown (`DebugProbeDomain.reset`)
        let current_reset = self.current_reset_signal();
        let reset_label = match current_reset.as_deref() {
            Some(rst) => format!("Rst: {rst}"),
            None => "Rst: None".to_owned(),
        };
        let reset_tooltip = match current_reset.as_deref() {
            Some(rst) => format!(
                "Active-high capture domain reset: {rst} — click to change or clear (None uses auto reset)"
            ),
            None => {
                "Optional active-high capture domain reset signal (use conditioned rst, not raw active-low rst_n; None runs without tapping a reset)"
                    .to_owned()
            }
        };
        let reset_candidates = self
            .cached_signal_tree
            .as_ref()
            .map(collect_reset_candidates)
            .unwrap_or_default();
        let current_reset_for_menu = current_reset.clone();
        let panel_for_reset = cx.entity();
        let reset_picker = dropdown_button("dbg-reset-picker", reset_label, cx)
            .small()
            .flex_shrink_0()
            .disabled_flat(clock_disabled)
            .tooltip(reset_tooltip)
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.max_h(px(320.0)).scrollable(true);
                let panel_clear = panel_for_reset.clone();
                menu = menu.item(
                    PopupMenuItem::new("None (auto)")
                        .checked(current_reset_for_menu.is_none())
                        .on_click(move |_, _, cx| {
                            panel_clear.update(cx, |this, cx| {
                                this.set_reset_signal(None, cx);
                            });
                        }),
                );

                let detected: Vec<&ResetCandidate> =
                    reset_candidates.iter().filter(|c| c.likely_reset).collect();
                let others: Vec<&ResetCandidate> = reset_candidates
                    .iter()
                    .filter(|c| !c.likely_reset)
                    .collect();

                if !detected.is_empty() {
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("Detected Resets (active-high)").disabled(true));
                    for cand in detected {
                        let panel = panel_for_reset.clone();
                        let path = cand.full_path.clone();
                        let is_selected = current_reset_for_menu.as_deref() == Some(path.as_str());
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "{}  ({})",
                                cand.full_path, cand.kind_label
                            ))
                            .checked(is_selected)
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |this, cx| {
                                    this.set_reset_signal(Some(path.clone()), cx);
                                });
                            }),
                        );
                    }
                }

                if !others.is_empty() {
                    menu = menu
                        .separator()
                        .item(PopupMenuItem::new("Other 1-bit Signals").disabled(true));
                    for cand in others {
                        let panel = panel_for_reset.clone();
                        let path = cand.full_path.clone();
                        let is_selected = current_reset_for_menu.as_deref() == Some(path.as_str());
                        menu = menu.item(
                            PopupMenuItem::new(format!(
                                "{}  ({})",
                                cand.full_path, cand.kind_label
                            ))
                            .checked(is_selected)
                            .on_click(move |_, _, cx| {
                                panel.update(cx, |this, cx| {
                                    this.set_reset_signal(Some(path.clone()), cx);
                                });
                            }),
                        );
                    }
                }

                menu
            });

        // 3. RAM Depth single-select dropdown (NOT a multi-slider)
        let current_ram_depth = self.config.ram_depth;
        let panel_for_depth = cx.entity();
        let ram_depth_picker = dropdown_button(
            "dbg-ram-depth-picker",
            format!("RAM: {current_ram_depth}"),
            cx,
        )
        .flex_shrink_0()
        .tooltip("Capture buffer depth in BRAM words")
        .dropdown_menu(move |mut menu, _, _| {
            for &depth in RAM_DEPTH_OPTIONS {
                let panel = panel_for_depth.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("{depth} words"))
                        .checked(depth == current_ram_depth)
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |this, cx| {
                                if this.config.ram_depth != depth {
                                    this.config.ram_depth = depth;
                                    this.save_debug_config(cx);
                                }
                            });
                        }),
                );
            }
            menu
        });

        // 4. Profile MultiSlider with tradeoff tooltips (Auto tooltip shows board resolution)
        let auto_tooltip = match project_board {
            Some(b) => format!(
                "Automatically picks the best profile for {} (resolves to {:?}). Cu → Simple, Au → Balanced, Au+/Pt → Full.",
                b.name(),
                auto_profile_for_board
            ),
            None => "Automatically picks the best profile for the project board (Cu → Simple, Au → Balanced, Au+/Pt → Full).".to_owned(),
        };
        let panel_for_profile = cx.weak_entity();
        let profile_slider = multi_slider(
            "dbg-prof-slider",
            vec![
                MultiSliderOption::new(DebugProfileChoice::Auto, "Auto", "dbg-prof-auto")
                    .tooltip(auto_tooltip),
                MultiSliderOption::new(DebugProfileChoice::Simple, "Simple", "dbg-prof-simple")
                    .tooltip("Lowest LUT usage. Fixed BRAM depth, up to 255 probe bits, basic triggers. No runtime signal masking or RLE. Best for tight iCE40 / Cu designs."),
                MultiSliderOption::new(
                    DebugProfileChoice::Balanced,
                    "Balanced",
                    "dbg-prof-balanced",
                )
                .tooltip("Moderate LUT usage. Up to 128 probe bits with runtime signal masking (power-of-2 depth boost) and RLE compression. Ideal for Artix-7 Au (35T)."),
                MultiSliderOption::new(DebugProfileChoice::Full, "Full", "dbg-prof-full")
                    .tooltip("Highest LUT usage. Up to 256 probe bits (128 active per capture), bit-exact packing, paged RLE + delta compression, and advanced triggers. Ideal for Au+ / Pt V2."),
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

        let build_disabled = project_info.is_none()
            || !self.config.enabled
            || selected_signals.is_empty()
            || exceeds_cap;

        let leading_controls =
            self.render_toolbar_leading_controls(project_info.is_some(), window, cx);
        let setup_toolbar_content = div()
            .flex_none()
            .min_w_full()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_1p5()
            .pr_2()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .child(clock_picker)
                    .child(ram_depth_picker)
                    .child(profile_slider),
            )
            .child(
                primary_button("dbg-build-project", "Build", cx)
                    .flex_shrink_0()
                    .disabled_flat(build_disabled)
                    .icon(Icon::default().path("alchitry/icons/build.svg"))
                    .on_click(cx.listener(|_, _, window, cx| {
                        window.dispatch_action(Box::new(BuildProject), cx);
                    })),
            );
        let config_bar = div()
            .id("hardware-debugger-toolbar")
            .test_support()
            .relative()
            .w_full()
            .h(debugger_toolbar_height(window))
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .font_family(theme.font_family.clone())
            .child(leading_controls)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-setup-toolbar-scroll")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_row()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .child(setup_toolbar_content)
                            .smooth_scroll(&self.setup_toolbar_scroll)
                            .map_vertical_wheel_to_horizontal(),
                    )
                    .horizontal_scrollbar(self.setup_toolbar_scroll.scroll_handle()),
            );

        let clock_timing_warning_banner = clock_timing_unknown.then(|| {
            div()
                .id("dbg-setup-clock-freq-warning")
                .test_support()
                .flex_none()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.warning.alpha(0.14))
                .border_b_1()
                .border_color(theme.warning.alpha(0.35))
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .xsmall()
                        .flex_shrink_0()
                        .text_color(theme.warning),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_xs()
                        .text_color(theme.warning)
                        .child(format!(
                            "Clock timing for '{current_clock}' is unknown — constrain it in .acf/.xdc/.sdc (or build to detect PLL/generated clocks), otherwise captures will display in cycles."
                        )),
                )
        });

        let error_banner = self.config_error.clone().map(|msg| {
            div()
                .flex_none()
                .px_3()
                .py_1p5()
                .border_b_1()
                .border_color(theme.danger.alpha(0.35))
                .bg(theme.danger.alpha(0.12))
                .text_xs()
                .text_color(theme.danger)
                .child(msg)
        });

        // Left Pane: Project Signals Tree
        let has_expanded = !self.expanded_tree_nodes.is_empty() && filter_lower.is_empty();
        let width_tier = self.signal_tree_width_tier.get();
        let mut tree_rows = if visible_tree_rows.is_empty() {
            div().flex().flex_col().gap_0p5().p_2().w_full()
        } else {
            div()
                .flex_none()
                .min_w_full()
                .flex()
                .flex_col()
                .gap_0p5()
                .p_2()
        };
        let selected_clock = self.current_clock_signal();
        let selected_reset = current_reset.clone();

        if visible_tree_rows.is_empty() {
            tree_rows = tree_rows.child(
                div()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(if project_info.is_none() {
                        "Open a project to browse signals."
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
                        unsupported_reason,
                    } => {
                        let idx = node_idx;
                        node_idx += 1;
                        let toggle_id = node_id.clone();
                        let has_distinct_type =
                            !module_name.is_empty() && instance_label != module_name;
                        let show_type =
                            has_distinct_type && !matches!(width_tier, SignalTreeWidthTier::Narrow);
                        let show_summary = matches!(width_tier, SignalTreeWidthTier::Full);
                        let summary = match (signal_count, child_count) {
                            (s, 0) => format!("{s} sig"),
                            (0, c) => format!("{c} inst"),
                            (s, c) => format!("{s} sig · {c} inst"),
                        };
                        let row_tooltip = if let Some(reason) = unsupported_reason {
                            Some(reason.to_owned())
                        } else if !show_summary || (has_distinct_type && !show_type) {
                            let header = if has_distinct_type {
                                format!("{instance_label} : {module_name}")
                            } else {
                                instance_label.clone()
                            };
                            Some(format!("{header} · {summary}"))
                        } else {
                            None
                        };
                        let show_right =
                            probed_count > 0 || unsupported_reason.is_some() || show_summary;
                        let mut module_row = div()
                            .id(("dbg-tree-node", idx))
                            .test_support()
                            .w_full()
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
                                    .flex_shrink_0()
                                    .child(
                                        Icon::new(if expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .xsmall()
                                        .flex_shrink_0()
                                        .text_color(theme.muted_foreground),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .font_semibold()
                                            .whitespace_nowrap()
                                            .text_color(if unsupported_reason.is_some() {
                                                theme.muted_foreground
                                            } else {
                                                theme.foreground
                                            })
                                            .child(instance_label),
                                    )
                                    .when(show_type, |el| {
                                        el.child(
                                            div()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_xs()
                                                .whitespace_nowrap()
                                                .text_color(theme.muted_foreground)
                                                .child(format!(": {module_name}")),
                                        )
                                    }),
                            )
                            .when(show_right, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_1p5()
                                        .flex_shrink_0()
                                        .when(unsupported_reason.is_some(), |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(theme.warning.alpha(0.14))
                                                    .text_xs()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.warning)
                                                    .child("unsupported"),
                                            )
                                        })
                                        .when(probed_count > 0, |el| {
                                            el.child(
                                                div()
                                                    .px_1p5()
                                                    .rounded_sm()
                                                    .bg(theme.primary.alpha(0.16))
                                                    .text_xs()
                                                    .font_semibold()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.primary)
                                                    .child(format!("{probed_count} probed")),
                                            )
                                        })
                                        .when(show_summary, |el| {
                                            el.child(
                                                div()
                                                    .text_xs()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.muted_foreground)
                                                    .child(summary),
                                            )
                                        }),
                                )
                            });
                        if let Some(tip) = row_tooltip {
                            module_row = module_row
                                .tooltip(move |window, cx| labs_tooltip(tip.clone(), window, cx));
                        }
                        tree_rows = tree_rows.child(module_row);
                    }
                    VisibleSignalTreeRow::Signal {
                        local_name,
                        full_path,
                        kind_label,
                        width_hint,
                        depth,
                        checked,
                        unsupported_reason,
                    } => {
                        let idx = sig_idx;
                        sig_idx += 1;
                        let is_clock = full_path == selected_clock;
                        let is_reset = selected_reset.as_deref() == Some(full_path.as_str());
                        let is_disabled = unsupported_reason.is_some() && !checked;
                        let check_path = full_path.clone();
                        let row_path = full_path;
                        let mut signal_row = div()
                            .id(("dbg-signal-row", idx))
                            .test_support()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pl(px(depth as f32 * 16.0 + 20.0))
                            .pr_2()
                            .py_0p5()
                            .rounded_sm()
                            .when(is_disabled, |el| el.opacity(0.55))
                            .when(!is_disabled, |el| {
                                el.cursor_pointer()
                                    .hover(move |el| el.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.set_probe_signal_selected(&row_path, !checked, cx);
                                    }))
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_shrink_0()
                                    .child(
                                        Checkbox::new(("dbg-signal-check", idx))
                                            .checked(checked)
                                            .disabled(is_disabled)
                                            .accessibility_label(format!(
                                                "Probe signal {check_path}"
                                            ))
                                            .on_click(cx.listener(
                                                move |this, next_checked: &bool, _, cx| {
                                                    cx.stop_propagation();
                                                    if !is_disabled || !*next_checked {
                                                        this.set_probe_signal_selected(
                                                            &check_path,
                                                            *next_checked,
                                                            cx,
                                                        );
                                                    }
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .flex_shrink_0()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .child(
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_color(if unsupported_reason.is_some() {
                                                        theme.muted_foreground
                                                    } else if checked {
                                                        theme.primary
                                                    } else {
                                                        theme.foreground
                                                    })
                                                    .child(local_name),
                                            )
                                            .children(width_hint.map(|w| {
                                                div()
                                                    .whitespace_nowrap()
                                                    .text_color(theme.muted_foreground)
                                                    .child(w)
                                            })),
                                    )
                                    .when(is_clock, |el| {
                                        let badge_color = if clock_timing_unknown {
                                            theme.warning
                                        } else {
                                            theme.primary
                                        };
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(badge_color.alpha(0.14))
                                                .text_xs()
                                                .whitespace_nowrap()
                                                .text_color(badge_color)
                                                .child("clock"),
                                        )
                                    })
                                    .when(is_reset, |el| {
                                        el.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .rounded_sm()
                                                .bg(theme.info.alpha(0.14))
                                                .text_xs()
                                                .whitespace_nowrap()
                                                .text_color(theme.info)
                                                .child("reset"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(theme.muted.alpha(0.55))
                                    .text_xs()
                                    .whitespace_nowrap()
                                    .text_color(theme.muted_foreground)
                                    .flex_shrink_0()
                                    .child(kind_label),
                            );
                        if let Some(reason) = unsupported_reason {
                            signal_row = signal_row.tooltip(move |window, cx| {
                                labs_tooltip(reason.to_owned(), window, cx)
                            });
                        }
                        tree_rows = tree_rows.child(signal_row);
                    }
                }
            }
        }

        let panel_for_tree_resize = cx.entity().downgrade();
        let tree_width_tier_cell = self.signal_tree_width_tier.clone();
        let tree_width_observer = canvas(
            move |bounds, window, cx| {
                let width_px = f32::from(bounds.size.width);
                let rem_px = f32::from(window.rem_size()).max(12.0);
                if width_px > 1.0 {
                    let next_tier = SignalTreeWidthTier::from_rems(width_px / rem_px);
                    if tree_width_tier_cell.get() != next_tier {
                        tree_width_tier_cell.set(next_tier);
                        let panel = panel_for_tree_resize.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = panel.update(cx, |_, cx| cx.notify());
                        });
                    }
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0();

        let left_pane =
            div()
                .id("dbg-setup-signals-pane")
                .test_support()
                .size_full()
                .flex()
                .flex_col()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .min_h(window.rem_size() * 2.75)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.secondary.alpha(0.2))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .child(
                                    div().text_xs().font_semibold().whitespace_nowrap().child(
                                        format!("Project Signals ({total_project_signals})"),
                                    ),
                                )
                                .when(has_expanded, |el| {
                                    el.child(
                                        ghost_button("dbg-tree-collapse-all", "Collapse All")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.expanded_tree_nodes.clear();
                                                cx.notify();
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(120.))
                                .max_w(px(200.))
                                .child(text_input(&self.signal_filter_input)),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(tree_width_observer)
                        .child(
                            div()
                                .id("dbg-signal-tree-scroll")
                                .size_full()
                                .flex()
                                .flex_row()
                                .items_start()
                                .overflow_scroll()
                                .child(tree_rows)
                                .smooth_scroll(&self.signal_tree_scroll),
                        )
                        .scrollbar(self.signal_tree_scroll.scroll_handle(), ScrollbarAxis::Both),
                );

        // Right Pane: Selected Probes (no radix here — moved to Capture!)
        let mut selected_rows = div().flex().flex_col().gap_1().p_2().w_full();
        if selected_signals.is_empty() {
            selected_rows = selected_rows.child(
                div()
                    .p_4()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Check signals in Project Signals or enter a probe expression above (e.g. mem[0], pkt.hdr, bus[7:0], bus[0 +: 4])."),
            );
        } else {
            for (idx, sig) in selected_signals.iter().enumerate() {
                let width_label = match sig.width.or_else(|| width_map.get(&sig.path).copied()) {
                    Some(w) => format!("[{w}b]"),
                    None => "[?b]".to_owned(),
                };
                selected_rows = selected_rows.child(
                    div()
                        .id(("dbg-selected-probe", idx))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary.alpha(0.28))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.foreground)
                                        .min_w_0()
                                        .truncate()
                                        .child(sig.path.clone()),
                                )
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .flex_shrink_0()
                                        .child(width_label),
                                ),
                        )
                        .child(
                            icon_button(
                                ("dbg-cfg-remove", idx),
                                Icon::default().path("alchitry/icons/close.svg"),
                                "Remove Probe",
                            )
                            .small()
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.remove_probe_signal(idx, cx);
                                },
                            )),
                        ),
                );
            }
        }

        let limit_notice = if exceeds_cap {
            Some(
                div()
                    .id("dbg-probe-limit-error")
                    .test_support()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(theme.danger.alpha(0.14))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.danger)
                    .child(format!("Exceeds {max_bits}b {resolved_profile:?} limit")),
            )
        } else if full_capture_warn {
            Some(
                div()
                    .id("dbg-probe-limit-warning")
                    .test_support()
                    .px_1p5()
                    .py_0p5()
                    .rounded_sm()
                    .bg(theme.warning.alpha(0.16))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.warning)
                    .child("Max 128b active per capture"),
            )
        } else {
            None
        };

        let manual_add_disabled =
            project_info.is_none() || self.manual_probe_expr.trim().is_empty();
        let right_pane = div()
            .id("dbg-setup-selected-pane")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .min_h(window.rem_size() * 2.75)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.secondary.alpha(0.2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(div().text_xs().font_semibold().child("Selected Probes"))
                            .child(
                                div()
                                    .id("dbg-selected-summary")
                                    .test_support()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(if has_unknown_width {
                                        format!(
                                            "({})[{total_selected_bits}+b]",
                                            selected_signals.len()
                                        )
                                    } else {
                                        format!(
                                            "({})[{total_selected_bits}b]",
                                            selected_signals.len()
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .children(limit_notice)
                            .when(!selected_signals.is_empty(), |el| {
                                el.child(ghost_button("dbg-clear-probes", "Clear").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.clear_all_probes(cx);
                                    }),
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.background)
                    .child(reset_picker)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(text_input(&self.manual_probe_input)),
                    )
                    .child(
                        secondary_button("dbg-add-manual-probe", "Add", cx)
                            .small()
                            .disabled_flat(manual_add_disabled)
                            .tooltip("Add a hierarchical signal or SV slice/member expression (e.g. mem[0], pkt.hdr, bus[7:0], bus[0 +: 4])")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_manual_probe_expr(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-selected-probes-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .child(selected_rows)
                            .smooth_scroll(&self.selected_probes_scroll),
                    )
                    .vertical_scrollbar(self.selected_probes_scroll.scroll_handle()),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(config_bar)
            .children(clock_timing_warning_banner)
            .children(error_banner)
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    h_resizable("dbg-setup-split")
                        .with_state(&self.setup_split_state)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel()
                                .size(px(460.0))
                                .size_range(px(240.0)..px(1200.0))
                                .child(left_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(240.0)..Pixels::MAX)
                                .child(right_pane),
                        ),
                ),
            )
            .into_any_element()
    }

    fn render_stream_meters(
        &self,
        is_streaming_active: bool,
        cx: &Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let theme = cx.theme();
        let show_stream_meters =
            self.state.streaming_mode || is_streaming_active || self.stream_telemetry.is_some();
        let telemetry_snapshot = self.stream_telemetry;
        let dropped_total = telemetry_snapshot.map_or(self.last_capture_dropped, |t| {
            t.dropped_cycles.max(self.last_capture_dropped)
        });
        let overflow_seen = telemetry_snapshot.is_some_and(|t| t.overflow_seen)
            || self.live_status.as_ref().is_some_and(|s| s.overflow_seen);
        let has_drops =
            telemetry_snapshot.is_some_and(|t| t.has_drops()) || dropped_total > 0 || overflow_seen;
        let has_link_errors = telemetry_snapshot.is_some_and(|t| t.has_link_errors());
        let seq_gaps = telemetry_snapshot.map_or(0, |t| t.seq_gaps);
        let dropping_now = telemetry_snapshot.is_some_and(|t| t.dropping_now);

        let bandwidth_meter: Option<AnyElement> = show_stream_meters.then(|| {
            let (util_pct, rate_str, bar_color, tooltip_text) = match telemetry_snapshot {
                Some(t) => {
                    let pct = (t.utilization * 100.0).clamp(0.0, 100.0);
                    let color = if t.dropping_now || pct >= BW_DANGER_PCT {
                        theme.danger
                    } else if pct >= BW_WARN_PCT {
                        theme.warning
                    } else {
                        theme.success
                    };
                    let rate = format_bandwidth_bps(t.bytes_per_sec);
                    let max_rate = format_bandwidth_bps(t.max_bytes_per_sec.max(t.bytes_per_sec));
                    let tip = format!(
                        "Link bandwidth: {rate} / {max_rate} ({pct:.0}% used, peak {:.0}%, burst slot fill {:.0}%)\n\
                         FPGA FIFO overflow: {} · Dropped cycles: {} · Link framing gaps: {}",
                        (t.peak_utilization * 100.0).clamp(0.0, 100.0),
                        (t.slot_fill * 100.0).clamp(0.0, 100.0),
                        if overflow_seen { "YES" } else { "no" },
                        dropped_total,
                        t.seq_gaps,
                    );
                    (pct, format!("{pct:.0}% · {rate}"), color, tip)
                }
                None => (
                    0.0_f32,
                    "0% · 0 B/s".to_owned(),
                    theme.muted_foreground,
                    "Live stream link bandwidth utilization (waiting for stream)".to_owned(),
                ),
            };
            let bar_w_px = 52.0_f32;
            let fill_w_px = ((util_pct / 100.0) * bar_w_px).clamp(0.0, bar_w_px);
            let bw_aria = format!("BW {rate_str}");
            div()
                .id("dbg-bandwidth-meter")
                .test_support()
                .aria_label(bw_aria)
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_color(if dropping_now {
                    theme.danger.alpha(0.5)
                } else {
                    theme.border
                })
                .bg(theme.muted.alpha(0.28))
                .tooltip(move |window, cx| labs_tooltip(tooltip_text.clone(), window, cx))
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child("BW"),
                )
                .child(
                    div()
                        .w(px(bar_w_px))
                        .h(px(7.))
                        .rounded_full()
                        .bg(theme.muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(px(fill_w_px))
                                .rounded_full()
                                .bg(bar_color),
                        ),
                )
                .child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .text_xs()
                        .whitespace_nowrap()
                        .text_color(theme.foreground)
                        .child(rate_str),
                )
                .into_any_element()
        });

        let drop_state = if dropping_now {
            DropState::Dropping {
                dropped_cycles: dropped_total,
                seq_gaps,
            }
        } else if has_drops {
            DropState::Dropped {
                dropped_cycles: dropped_total,
                overflow_seen,
                seq_gaps,
            }
        } else if has_link_errors {
            DropState::LinkError { seq_gaps }
        } else {
            DropState::Clean
        };

        let show_drop_indicator = show_stream_meters || drop_state != DropState::Clean;
        let drop_indicator: Option<AnyElement> = show_drop_indicator.then(|| {
            let (label, color, tip) = match drop_state {
                DropState::Dropping {
                    dropped_cycles,
                    seq_gaps,
                } => {
                    let text = if dropped_cycles > 0 {
                        format!("DROPPING · {dropped_cycles} cyc")
                    } else {
                        "DROPPING DATA".to_owned()
                    };
                    let tip = if seq_gaps > 0 {
                        format!(
                            "Data is being dropped: FPGA stream FIFO overflowed (also saw {seq_gaps} link framing gap(s)). Enable RLE/Delta, mask unused signals, or increase Decim ÷."
                        )
                    } else {
                        "Data is being dropped: FPGA stream FIFO overflowed. Enable RLE/Delta, mask unused signals, or increase Decim ÷.".to_owned()
                    };
                    (text, theme.danger, tip)
                }
                DropState::Dropped {
                    dropped_cycles,
                    overflow_seen,
                    seq_gaps,
                } => {
                    let text = if dropped_cycles > 0 {
                        format!("Dropped {dropped_cycles} cyc")
                    } else {
                        "FIFO overflow".to_owned()
                    };
                    (
                        text,
                        theme.danger,
                        format!(
                            "Data loss occurred during capture (FIFO overflow: {}, dropped cycles: {}, link framing gaps: {}).",
                            if overflow_seen { "yes" } else { "no" },
                            dropped_cycles,
                            seq_gaps
                        ),
                    )
                }
                DropState::LinkError { seq_gaps } => (
                    format!("Link err · {seq_gaps}"),
                    theme.warning,
                    format!(
                        "Link framing integrity warning: {seq_gaps} intra-burst micro-frame sequence gap(s) detected (not an FPGA FIFO overflow). Check JTAG cable or lower TCK frequency."
                    ),
                ),
                DropState::Clean => (
                    "0 drops".to_owned(),
                    theme.success,
                    "No dropped cycles, FIFO overflows, or link framing errors detected.".to_owned(),
                ),
            };
            div()
                .id("dbg-drop-indicator")
                .test_support()
                .aria_label(label.clone())
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_full()
                .border_1()
                .border_color(color.alpha(0.45))
                .bg(color.alpha(0.14))
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .font_semibold()
                .whitespace_nowrap()
                .text_color(color)
                .tooltip(move |window, cx| labs_tooltip(tip.clone(), window, cx))
                .child(div().size(px(6.)).rounded_full().bg(color))
                .child(label)
                .into_any_element()
        });

        (bandwidth_meter, drop_indicator)
    }

    fn render_capture_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let connected = self.connection.is_some();
        let has_core = self.state.connected_info.is_some();
        let is_streaming_active = matches!(
            self.live_status.as_ref().map(|s| s.state),
            Some(CaptureState::Streaming)
        ) || self.pending_capture_mode == Some(true);
        let is_trigger_armed = matches!(
            self.live_status.as_ref().map(|s| s.state),
            Some(CaptureState::Armed | CaptureState::PostTrigger)
        ) || self.pending_capture_mode == Some(false);
        let is_running = is_streaming_active || is_trigger_armed;
        let masking_enabled = self.state.supports_signal_masking();
        let supports_rle = self.state.supports_rle();
        let supports_stream = self.state.supports_streaming();
        let is_full = self
            .state
            .connected_info
            .as_ref()
            .is_some_and(|i| i.profile == DebugProfile::Full);
        let has_wave = self.state.last_waveform.is_some();
        let manifest_cycle_mode = self.state.is_cycle_mode();
        let waveform_cycle_mode = self.state.last_waveform_cycle_mode;

        // Board connection controls (NO transport selector — Xilinx uses JTAG, Cu uses SPI)
        let connection_controls = BoardConnectionControls::new(
            cx.entity(),
            "dbg-device-picker",
            "dbg-connect-toggle",
            "dbg-auto-reconnect-toggle",
            &self.board_connection,
            connected,
            self.auto_reconnect_on_load,
            |panel, device, _, cx| {
                panel.board_connection.select(Some(device));
                cx.notify();
            },
            |panel, window, cx| panel.connect(window, cx),
            |panel, _, cx| panel.disconnect(None, cx),
            |panel, _, cx| panel.toggle_auto_reconnect(cx),
        )
        .render(cx);

        let capture_mode_slider = supports_stream.then(|| {
            let panel = cx.weak_entity();
            MultiSlider::new(
                "dbg-capture-mode-slider",
                vec![
                    MultiSliderOption::new(false, "Trigger", "dbg-mode-trigger")
                        .tooltip("Capture a single triggered buffer"),
                    MultiSliderOption::new(true, "Stream", "dbg-mode-stream")
                        .tooltip("Continuously stream live captures"),
                ],
                self.state.streaming_mode,
                move |streaming, _window, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        if this.state.streaming_mode != streaming {
                            this.state.streaming_mode = streaming;
                            cx.notify();
                        }
                    });
                },
            )
            .disabled(is_running)
            .render(window, cx)
        });

        let arm_or_stop_btn: AnyElement = if is_streaming_active {
            danger_button("dbg-arm-capture", "Stop", cx)
                .flex_shrink_0()
                .disabled_flat(!has_core)
                .icon(Icon::default().path("alchitry/icons/pause.svg"))
                .on_click(cx.listener(|this, _, _, cx| this.stop_capture(cx)))
                .into_any_element()
        } else if is_trigger_armed {
            danger_button("dbg-arm-capture", "Cancel", cx)
                .flex_shrink_0()
                .disabled_flat(!has_core)
                .icon(Icon::default().path("alchitry/icons/close.svg"))
                .on_click(cx.listener(|this, _, _, cx| this.stop_capture(cx)))
                .into_any_element()
        } else {
            primary_button(
                "dbg-arm-capture",
                if self.state.streaming_mode {
                    "Start Stream"
                } else {
                    "Arm"
                },
                cx,
            )
            .flex_shrink_0()
            .disabled_flat(!has_core)
            .icon(Icon::default().path("alchitry/icons/play.svg"))
            .on_click(cx.listener(|this, _, _, cx| this.arm_capture(cx)))
            .into_any_element()
        };

        let force_btn = secondary_button("dbg-force-trigger", "Force Trigger", cx)
            .flex_shrink_0()
            .disabled_flat(!has_core || self.state.streaming_mode || is_streaming_active)
            .on_click(cx.listener(|this, _, _, cx| this.force_trigger(cx)));

        // Single authoritative status pill (no redundant FSM badge + status sentence)
        let (status_text, status_color) = if let Some(err) = &self.last_error {
            (err.clone(), theme.danger)
        } else {
            match self.live_status.as_ref().map(|s| s.state) {
                Some(CaptureState::Armed) => {
                    ("Armed — waiting for trigger".to_owned(), theme.warning)
                }
                Some(CaptureState::PostTrigger) => ("Post-Trigger…".to_owned(), theme.primary),
                Some(CaptureState::Streaming) => {
                    if self.live_status.as_ref().is_some_and(|s| s.overflow_seen) {
                        ("Streaming live (FIFO overflow)".to_owned(), theme.warning)
                    } else {
                        ("Streaming live".to_owned(), theme.success)
                    }
                }
                Some(CaptureState::Done) => {
                    if let Some(samples) = self.last_capture_samples {
                        let dropped = if self.last_capture_dropped > 0 {
                            format!(" ({} dropped)", self.last_capture_dropped)
                        } else {
                            String::new()
                        };
                        (
                            format!("Captured · {samples} samples{dropped}"),
                            theme.success,
                        )
                    } else {
                        ("Done".to_owned(), theme.success)
                    }
                }
                Some(CaptureState::Idle) => {
                    let transport_label = self
                        .connection
                        .as_ref()
                        .map(|c| match c.board.family() {
                            FpgaFamily::Artix7 => "JTAG",
                            FpgaFamily::Ice40 => "SPI",
                        })
                        .unwrap_or("Connected");
                    (format!("Idle · {transport_label}"), theme.muted_foreground)
                }
                _ => {
                    if self.paused_for_load.is_some() {
                        ("Paused for load…".to_owned(), theme.warning)
                    } else if self.reconnecting_after_load {
                        ("Reconnecting…".to_owned(), theme.warning)
                    } else if connected {
                        ("Connecting…".to_owned(), theme.warning)
                    } else {
                        ("Disconnected".to_owned(), theme.muted_foreground)
                    }
                }
            }
        };

        let has_project = self.shared.session.borrow().is_some();
        let leading_controls = self.render_toolbar_leading_controls(has_project, window, cx);
        let capture_toolbar_content = div()
            .flex_none()
            .min_w_full()
            .h_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .pr_2p5()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(connection_controls)
                    .child(div().w(px(1.)).h(px(18.)).flex_none().bg(theme.border))
                    .children(capture_mode_slider)
                    .child(arm_or_stop_btn)
                    .child(force_btn),
            )
            .child(
                div()
                    .id("dbg-fsm-state")
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2p5()
                    .py_0p5()
                    .rounded_full()
                    .border_1()
                    .border_color(status_color.alpha(0.4))
                    .bg(status_color.alpha(0.14))
                    .text_xs()
                    .font_semibold()
                    .whitespace_nowrap()
                    .text_color(status_color)
                    .child(div().size(px(6.)).rounded_full().bg(status_color))
                    .child(status_text),
            );
        let row1 = div()
            .id("hardware-debugger-toolbar")
            .test_support()
            .relative()
            .w_full()
            .h(debugger_toolbar_height(window))
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .font_family(theme.font_family.clone())
            .child(leading_controls)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("dbg-capture-toolbar-scroll")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .flex_row()
                            .overflow_x_scroll()
                            .restrict_scroll_to_axis()
                            .child(capture_toolbar_content)
                            .smooth_scroll(&self.capture_toolbar_scroll)
                            .map_vertical_wheel_to_horizontal(),
                    )
                    .horizontal_scrollbar(self.capture_toolbar_scroll.scroll_handle()),
            );

        let mismatch_banner = self.state.schema_mismatch.then(|| {
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1p5()
                .bg(theme.danger.alpha(0.12))
                .border_b_1()
                .border_color(theme.danger.alpha(0.35))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.danger)
                        .child("Loaded bitstream does not match build/debug_manifest.json — rebuild and reload to sync signal names."),
                )
                .child(
                    secondary_button("dbg-mismatch-rebuild", "Rebuild", cx)
                        .flex_shrink_0()
                        .on_click(cx.listener(|_, _, window, cx| {
                            window.dispatch_action(Box::new(BuildProject), cx);
                        })),
                )
        });

        let clock_freq_warning = ((has_core || self.state.manifest.is_some())
            && manifest_cycle_mode)
            .then(|| {
                let msg = match self.state.manifest.as_ref() {
                    Some(manifest) => format!(
                        "Clock frequency for '{}' could not be determined from build constraints — displaying waveform in cycles.",
                        manifest.clock_signal
                    ),
                    None => "No build manifest loaded — displaying waveform in cycles.".to_owned(),
                };
                div()
                    .id("dbg-clock-freq-warning")
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .bg(theme.warning.alpha(0.14))
                    .border_b_1()
                    .border_color(theme.warning.alpha(0.35))
                    .child(div().text_xs().text_color(theme.warning).child(msg))
            });

        // Row 2: Capture options & live depth budget | Waveform navigation
        let current_pre_pct = self.state.pre_trigger_percent;
        let panel_for_pre = cx.entity();
        let pre_trigger_dropdown =
            dropdown_button("dbg-pre-trigger-picker", format!("{current_pre_pct}%"), cx)
                .small()
                .flex_shrink_0()
                .tooltip("Percentage of capture buffer recorded before the trigger")
                .dropdown_menu(move |mut menu, _, _| {
                    for &pct in PRE_TRIGGER_PRESETS {
                        let panel = panel_for_pre.clone();
                        menu = menu.item(
                            PopupMenuItem::new(format!("{pct}%"))
                                .checked(pct == current_pre_pct)
                                .on_click(move |_, _, cx| {
                                    panel.update(cx, |this, cx| {
                                        if this.state.pre_trigger_percent != pct {
                                            this.state.pre_trigger_percent = pct;
                                            cx.notify();
                                        }
                                    });
                                }),
                        );
                    }
                    menu
                });

        let depth = self.state.effective_uncompressed_depth();
        let active_bits = self.state.enabled_bit_count();
        let total_bits: usize = self.state.rows.iter().map(|r| r.width as usize).sum();
        let depth_text = if has_core {
            if masking_enabled {
                let base_depth = self
                    .state
                    .connected_info
                    .as_ref()
                    .map_or(1, |i| usize::from(i.ram_depth).max(1));
                let mult = depth as f64 / base_depth as f64;
                if mult > 1.05 {
                    format!("{active_bits}/{total_bits}b active → {depth} samples ({mult:.1}×)")
                } else {
                    format!("{active_bits}/{total_bits}b active → {depth} samples")
                }
            } else {
                format!("{total_bits}b · {depth} samples")
            }
        } else if let Some(ref manifest) = self.state.manifest {
            format!(
                "{}b · {} words (offline)",
                manifest.probe_width, manifest.ram_depth
            )
        } else {
            "No probes built".to_owned()
        };

        let cursor_readout = self.state.last_waveform.as_ref().map(|wave| {
            let vp = self.waveform_viewport.borrow();
            let cur_val = vp.inspect_time_ps();
            if waveform_cycle_mode {
                if let Some(ref_val) = vp.ref_cursor_ps {
                    let delta = cur_val as i128 - ref_val as i128;
                    let sign = if delta >= 0 { "+" } else { "" };
                    format!("C: {cur_val} cyc  ·  Δ: {sign}{delta} cyc")
                } else {
                    format!("C: {cur_val} cyc")
                }
            } else {
                let cur = format_time_ps(cur_val);
                if let Some(delta) = vp.delta_label(wave.clock_period_ps) {
                    format!("C: {cur}  ·  {delta}")
                } else {
                    format!("C: {cur}")
                }
            }
        });

        let (bandwidth_meter, drop_indicator) = self.render_stream_meters(is_streaming_active, cx);

        let row2 = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .when(!self.state.streaming_mode, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Pre-trigger"),
                                )
                                .child(pre_trigger_dropdown),
                        )
                    })
                    .when(supports_rle, |el| {
                        let rle_on = self.state.rle_enabled;
                        el.child(
                            toggle_button("dbg-toggle-rle", "RLE", rle_on, cx)
                                .small()
                                .tooltip(
                                    "Run-length encode repeated cycles to extend capture depth",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.rle_enabled = !this.state.rle_enabled;
                                    cx.notify();
                                })),
                        )
                    })
                    .when(is_full && supports_rle && self.state.rle_enabled, |el| {
                        let delta_on = self.state.delta_enabled;
                        el.child(
                            toggle_button("dbg-toggle-delta", "Delta", delta_on, cx)
                                .small()
                                .tooltip("Toggle sparse-byte delta compression (Full profile)")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.state.delta_enabled = !this.state.delta_enabled;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        toggle_button("dbg-more-options", "More", self.show_more_options, cx)
                            .small()
                            .tooltip("Configure holdoff cycles and decimation divider")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_more_options = !this.show_more_options;
                                cx.notify();
                            })),
                    )
                    .when(self.show_more_options, |el| {
                        let holdoff_invalid = self
                            .holdoff_input
                            .read(cx)
                            .value()
                            .trim()
                            .parse::<u16>()
                            .is_err();
                        let decim_invalid = !self
                            .decim_input
                            .read(cx)
                            .value()
                            .trim()
                            .parse::<u32>()
                            .is_ok_and(|v| v >= 1);
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Holdoff"),
                                )
                                .child(
                                    div().w(px(64.)).child(
                                        text_input(&self.holdoff_input)
                                            .invalid(holdoff_invalid)
                                            .small(),
                                    ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .pl_1()
                                        .child("Decim ÷"),
                                )
                                .child(div().w(px(60.)).child(
                                    text_input(&self.decim_input).invalid(decim_invalid).small(),
                                )),
                        )
                    })
                    .child(div().w(px(1.)).h(px(16.)).bg(theme.border))
                    .child(
                        div()
                            .id("dbg-depth-readout")
                            .test_support()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(depth_text),
                    )
                    .children(bandwidth_meter)
                    .children(drop_indicator),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(cursor_readout.map(|txt| {
                        div()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .pr_1p5()
                            .child(txt)
                    }))
                    .when(self.state.streaming_mode || is_streaming_active, |el| {
                        let follow_on = self.live_follow;
                        el.child(
                            toggle_button("dbg-wave-follow", "Follow", follow_on, cx)
                                .small()
                                .tooltip(
                                    "Oscilloscope live follow — roll zoomed view with latest incoming samples",
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.live_follow = !this.live_follow;
                                    if this.live_follow {
                                        this.snap_viewport_to_live_edge();
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        ghost_button("dbg-wave-zoom-out", "−")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Zoom Out")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.waveform_viewport.borrow_mut().zoom_around(0.5, 1.35);
                                cx.notify();
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-zoom-in", "+")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Zoom In")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.waveform_viewport.borrow_mut().zoom_around(0.5, 0.72);
                                cx.notify();
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-fit", "Fit")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Fit Waveform")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.waveform_viewport.borrow_mut().fit_to_duration();
                                cx.notify();
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-trigger", "T")
                            .small()
                            .disabled_flat(
                                !has_wave
                                    || self
                                        .state
                                        .last_waveform
                                        .as_ref()
                                        .is_none_or(|w| w.trigger_marker.is_none()),
                            )
                            .tooltip("Jump to Trigger")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_to_trigger(cx);
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-prev-edge", "‹")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Previous edge on selected signal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_edge(false, cx);
                            })),
                    )
                    .child(
                        ghost_button("dbg-wave-next-edge", "›")
                            .small()
                            .disabled_flat(!has_wave)
                            .tooltip("Next edge on selected signal")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.jump_edge(true, cx);
                            })),
                    ),
            );

        // If no probes are loaded at all (neither manifest nor connected core), show clean empty state
        if self.state.rows.is_empty() {
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(row1)
                .children(mismatch_banner)
                .children(clock_freq_warning)
                .child(row2)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .child(
                            div()
                                .max_w(px(420.))
                                .p_5()
                                .rounded_md()
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.secondary.alpha(0.25))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_2p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .child("No hardware debugger probes built yet"),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Select signals in Probe Setup, enable Include in Build, and build & load your FPGA to start capturing."),
                                )
                                .child(
                                    div().pt_1().child(
                                        primary_button("dbg-go-to-setup", "Open Probe Setup", cx)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.active_tab = DebuggerViewTab::ProbeSetup;
                                                cx.notify();
                                            })),
                                    ),
                                ),
                        ),
                )
                .into_any_element();
        }

        // Unified Signal Table (left) + Embedded Waveform Canvas (right), locked 1:1 vertically!
        let inspect_ps = self.waveform_viewport.borrow().inspect_time_ps();
        let visual_row_count: usize = self
            .state
            .rows
            .iter()
            .map(|row| {
                let can_expand = row.width > 1 && row.width <= MAX_EXPANDABLE_BIT_CHILDREN;
                if can_expand && self.expanded_capture_signals.contains(&row.lucid_path) {
                    1 + row.width as usize
                } else {
                    1
                }
            })
            .sum();
        let total_content_h = visual_row_count as f32 * DEBUGGER_ROW_HEIGHT_PX;
        let max_scroll = (total_content_h - 120.0).max(0.0);
        self.capture_scroll_y = self.capture_scroll_y.clamp(0.0, max_scroll);
        let scroll_y = self.capture_scroll_y;
        let has_any_trigger = self.state.has_any_trigger();

        let viewport_h = {
            let measured = self.capture_list_height.get();
            if measured > 1.0 { measured } else { 900.0 }
        };
        let first_visible = (scroll_y / DEBUGGER_ROW_HEIGHT_PX).floor().max(0.0) as usize;
        let visible_count = (viewport_h / DEBUGGER_ROW_HEIGHT_PX).ceil() as usize + 3;
        let last_visible = (first_visible + visible_count).min(visual_row_count);

        let mut canvas_rows = Vec::with_capacity(visual_row_count);
        let mut signal_row_elements: Vec<AnyElement> =
            Vec::with_capacity((last_visible.saturating_sub(first_visible)) + 2);
        if first_visible > 0 {
            signal_row_elements.push(
                div()
                    .h(px(first_visible as f32 * DEBUGGER_ROW_HEIGHT_PX))
                    .flex_none()
                    .into_any_element(),
            );
        }
        let mut visual_row_keys = Vec::with_capacity(visual_row_count);
        let hover_bg = theme.muted.alpha(0.28);
        let wave_arc = self.state.last_waveform.clone();

        for (idx, row) in self.state.rows.iter().enumerate() {
            let row_enabled = !masking_enabled || row.enabled;
            let parent_key = CaptureRowKey::Signal(row.lucid_path.clone());
            let is_selected = self.selected_capture_row.as_ref() == Some(&parent_key);
            let trig_active = row.has_active_trigger();
            let value_radix = row.effective_value_radix();
            let canvas_radix = row.effective_canvas_radix();
            let can_expand = row.width > 1 && row.width <= MAX_EXPANDABLE_BIT_CHILDREN;
            let is_expanded = can_expand && self.expanded_capture_signals.contains(&row.lucid_path);
            let raw_wave_sig = self.state.wave_signal(&row.lucid_path);
            let wave_sig = match (&wave_arc, raw_wave_sig) {
                (Some(wave), Some(sig)) => {
                    Some(self.bit_children_cache.borrow_mut().arc_for(wave, sig))
                }
                _ => None,
            };

            let visual_idx = visual_row_keys.len();
            visual_row_keys.push(parent_key.clone());
            canvas_rows.push(DebuggerCanvasRow {
                signal: wave_sig.clone(),
                bit_index: None,
                radix: canvas_radix,
                signed: row.signed,
                enabled: row_enabled,
                selected: is_selected,
                has_trigger: trig_active,
            });

            if visual_idx >= first_visible && visual_idx < last_visible {
                let radix_label = radix_badge(row.radix);
                let value_text = if has_wave && row_enabled {
                    wave_sig
                        .as_deref()
                        .and_then(|sig| sig.value_at(inspect_ps))
                        .map(|val| val.format(value_radix, row.signed))
                        .unwrap_or_else(|| "—".to_owned())
                } else {
                    "—".to_owned()
                };

                let panel_for_radix = cx.entity();
                let current_radix = row.radix;
                let row_signed = row.signed;
                let row_analog = row.analog;
                let radix_cell: AnyElement = if row.width > 1 {
                    div()
                        .flex()
                        .items_center()
                        .gap_0p5()
                        .child(
                            dropdown_button(("dbg-radix", idx), radix_label, cx)
                                .xsmall()
                                .tooltip("Value display radix")
                                .dropdown_menu(move |mut menu, _, _| {
                                    for &(r, lbl) in RADIX_CHOICES {
                                        let panel = panel_for_radix.clone();
                                        menu = menu.item(
                                            PopupMenuItem::new(lbl)
                                                .checked(r == current_radix)
                                                .on_click(move |_, _, cx| {
                                                    panel.update(cx, |this, cx| {
                                                        this.state.set_signal_radix(idx, r);
                                                        cx.notify();
                                                    });
                                                }),
                                        );
                                    }
                                    menu
                                }),
                        )
                        .child(
                            compact_toggle_button(("dbg-signed", idx), "±", row_signed)
                                .tooltip("Interpret as signed (two's complement)")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.toggle_signal_signed(idx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            compact_toggle_button(("dbg-analog", idx), "∿", row_analog)
                                .tooltip("Display as analog waveform")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.state.toggle_signal_analog(idx);
                                    cx.notify();
                                })),
                        )
                        .into_any_element()
                } else {
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("1b")
                        .into_any_element()
                };

                let trig_cell: AnyElement = if row.width <= 1 {
                    let trig_label = trigger_rule_badge(row.bit_trigger(0));
                    compact_toggle_button(("dbg-trig", idx), trig_label, trig_active)
                        .tooltip("Cycle trigger rule (—, 0, 1, ↑, ↓, ↕)")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.state.cycle_trigger_rule(idx);
                            cx.notify();
                        }))
                        .into_any_element()
                } else {
                    let (summary_label, summary_tip) = multibit_trigger_summary(row);
                    let expand_for_trig = row.lucid_path.clone();
                    compact_toggle_button(("dbg-trig", idx), summary_label, trig_active)
                        .tooltip(summary_tip)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.expanded_capture_signals
                                .insert(expand_for_trig.clone());
                            cx.notify();
                        }))
                        .into_any_element()
                };

                let row_bg = if is_selected {
                    theme.primary.alpha(0.10)
                } else if visual_idx % 2 == 1 {
                    theme.muted.alpha(0.14)
                } else {
                    theme.background
                };
                let expand_path = row.lucid_path.clone();
                let click_key = parent_key;
                let expand_control: AnyElement = if can_expand {
                    let chevron = if is_expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    div()
                        .id(("dbg-row-expand", idx))
                        .test_support()
                        .flex_none()
                        .w(px(14.))
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .tooltip(move |window, cx| {
                            crate::ui::labs_tooltip(
                                if is_expanded {
                                    "Collapse bits"
                                } else {
                                    "Expand individual bits"
                                },
                                window,
                                cx,
                            )
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            if !this.expanded_capture_signals.remove(&expand_path) {
                                this.expanded_capture_signals.insert(expand_path.clone());
                            }
                            cx.notify();
                        }))
                        .child(
                            Icon::new(chevron)
                                .size(px(11.))
                                .text_color(theme.muted_foreground),
                        )
                        .into_any_element()
                } else {
                    div().flex_none().w(px(14.)).into_any_element()
                };

                signal_row_elements.push(
                    div()
                        .id(("dbg-row", idx))
                        .test_support()
                        .h(px(DEBUGGER_ROW_HEIGHT_PX))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .border_b_1()
                        .border_color(theme.border.alpha(0.35))
                        .bg(row_bg)
                        .when(!row_enabled, |el| el.opacity(0.48))
                        .hover(move |el| el.bg(hover_bg))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_capture_row = Some(click_key.clone());
                            cx.notify();
                        }))
                        .when(masking_enabled, |el| {
                            let enabled = row.enabled;
                            el.child(
                                div()
                                    .w(px(22.))
                                    .flex()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(
                                        Checkbox::new(("dbg-en", idx))
                                            .checked(enabled)
                                            .accessibility_label(format!(
                                                "Enable capture for {}",
                                                row.lucid_path
                                            ))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.state.toggle_signal_enabled(idx);
                                                cx.notify();
                                            })),
                                    ),
                            )
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .overflow_hidden()
                                .child(expand_control)
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(if row_enabled {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .truncate()
                                        .child(row.lucid_path.clone()),
                                )
                                .when(row.width > 1, |el| {
                                    el.child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .flex_shrink_0()
                                            .child(format!("[{}]", row.width)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w(px(62.))
                                .flex()
                                .justify_center()
                                .flex_shrink_0()
                                .child(trig_cell),
                        )
                        .child(
                            div()
                                .w(px(118.))
                                .flex()
                                .justify_center()
                                .flex_shrink_0()
                                .child(radix_cell),
                        )
                        .child(
                            div()
                                .w(px(76.))
                                .flex()
                                .justify_end()
                                .flex_shrink_0()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(if has_wave && row_enabled {
                                            theme.foreground
                                        } else {
                                            theme.muted_foreground
                                        })
                                        .truncate()
                                        .child(value_text),
                                ),
                        )
                        .into_any_element(),
                );
            }

            if is_expanded {
                let parent_value_at_inspect = if has_wave && row_enabled {
                    wave_sig.as_deref().and_then(|sig| sig.value_at(inspect_ps))
                } else {
                    None
                };
                for bit in 0..row.width {
                    let bit_key = CaptureRowKey::Bit {
                        path: row.lucid_path.clone(),
                        bit,
                    };
                    let bit_selected = self.selected_capture_row.as_ref() == Some(&bit_key);

                    let bit_rule = row.bit_trigger(bit as usize);
                    let bit_trig_active = bit_rule != TriggerRule::DontCare;
                    let bit_visual_idx = visual_row_keys.len();
                    visual_row_keys.push(bit_key.clone());
                    canvas_rows.push(DebuggerCanvasRow {
                        signal: if row_enabled { wave_sig.clone() } else { None },
                        bit_index: Some(bit),
                        radix: ValueRadix::Binary,
                        signed: false,
                        enabled: row_enabled,
                        selected: bit_selected,
                        has_trigger: bit_trig_active,
                    });

                    if bit_visual_idx < first_visible || bit_visual_idx >= last_visible {
                        continue;
                    }

                    let bit_value_text = parent_value_at_inspect
                        .as_ref()
                        .and_then(|val| val.bit_at(bit as usize))
                        .map(|b| b.as_str().to_owned())
                        .unwrap_or_else(|| "—".to_owned());
                    let bit_trig_label = trigger_rule_badge(bit_rule);
                    let bit_row_bg = if bit_selected {
                        theme.primary.alpha(0.10)
                    } else if bit_visual_idx % 2 == 1 {
                        theme.muted.alpha(0.14)
                    } else {
                        theme.background
                    };
                    let bit_click_key = bit_key;
                    let bit_elem_id = ((idx as u64) << 16) | u64::from(bit);
                    signal_row_elements.push(
                        div()
                            .id(("dbg-bit-row", bit_elem_id))
                            .test_support()
                            .h(px(DEBUGGER_ROW_HEIGHT_PX))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .border_b_1()
                            .border_color(theme.border.alpha(0.35))
                            .bg(bit_row_bg)
                            .when(!row_enabled, |el| el.opacity(0.48))
                            .hover(move |el| el.bg(hover_bg))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_capture_row = Some(bit_click_key.clone());
                                cx.notify();
                            }))
                            .when(masking_enabled, |el| {
                                el.child(div().w(px(22.)).flex_shrink_0())
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .pl(px(20.))
                                    .flex()
                                    .items_center()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(if row_enabled {
                                                theme.foreground.alpha(0.88)
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .truncate()
                                            .child(format!("{}[{bit}]", row.lucid_path)),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(62.))
                                    .flex()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(
                                        compact_toggle_button(
                                            ("dbg-bit-trig", bit_elem_id),
                                            bit_trig_label,
                                            bit_trig_active,
                                        )
                                        .tooltip("Cycle per-bit trigger rule (—, 0, 1, ↑, ↓, ↕)")
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.state
                                                    .cycle_bit_trigger_rule(idx, bit as usize);
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(118.))
                                    .flex()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("1b"),
                            )
                            .child(
                                div()
                                    .w(px(76.))
                                    .flex()
                                    .justify_end()
                                    .flex_shrink_0()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .font_family(theme.mono_font_family.clone())
                                            .text_xs()
                                            .text_color(if has_wave && row_enabled {
                                                theme.foreground
                                            } else {
                                                theme.muted_foreground
                                            })
                                            .truncate()
                                            .child(bit_value_text),
                                    ),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        if last_visible < visual_row_count {
            signal_row_elements.push(
                div()
                    .h(px(
                        (visual_row_count - last_visible) as f32 * DEBUGGER_ROW_HEIGHT_PX
                    ))
                    .flex_none()
                    .into_any_element(),
            );
        }

        let capture_list_height = self.capture_list_height.clone();
        let signal_list_pane = div()
            .id("dbg-capture-signal-list")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .overflow_hidden()
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(DEBUGGER_ROW_HEIGHT_PX));
                let max_s = (total_content_h - 120.0).max(0.0);
                this.capture_scroll_y =
                    (this.capture_scroll_y - f32::from(delta.y)).clamp(0.0, max_s);
                cx.notify();
                cx.stop_propagation();
            }))
            .child(
                div()
                    .h(px(DEBUGGER_RULER_HEIGHT_PX))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.muted.alpha(0.35))
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .when(masking_enabled, |el| {
                        el.child(div().w(px(22.)).flex().justify_center().child("En"))
                    })
                    .child(div().flex_1().min_w_0().child("Signal"))
                    .child(
                        div()
                            .w(px(62.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_0p5()
                            .child("Trig")
                            .when(has_any_trigger, |el| {
                                el.child(
                                    ghost_button("dbg-clear-triggers", "×")
                                        .xsmall()
                                        .tooltip("Clear all triggers")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.state.clear_all_triggers();
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(div().w(px(118.)).flex().justify_center().child("Format"))
                    .child(div().w(px(76.)).flex().justify_end().child("Value")),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(BoundsObserver::new(move |bounds| {
                        capture_list_height.set(f32::from(bounds.size.height));
                    }))
                    .child(
                        div()
                            .w_full()
                            .mt(px(-scroll_y))
                            .flex()
                            .flex_col()
                            .children(signal_row_elements),
                    ),
            );

        let panel_for_change = cx.entity().downgrade();
        let on_change = Rc::new(move |cx: &mut App| {
            let _ = panel_for_change.update(cx, |_, cx| cx.notify());
        });
        let panel_for_pan = cx.entity().downgrade();
        let on_user_pan: Option<canvas::CanvasChangeCallback> =
            Some(Rc::new(move |cx: &mut App| {
                let _ = panel_for_pan.update(cx, |this, _| {
                    this.live_follow = false;
                });
            }));
        let panel_for_select = cx.entity().downgrade();
        let keys_for_select = Arc::new(visual_row_keys);
        let on_select_row = Rc::new(move |visual_idx: usize, cx: &mut App| {
            if let Some(key) = keys_for_select.get(visual_idx).cloned() {
                let _ = panel_for_select.update(cx, |this, cx| {
                    this.selected_capture_row = Some(key);
                    cx.notify();
                });
            }
        });
        let panel_for_scroll = cx.entity().downgrade();
        let on_scroll_y = Rc::new(move |delta_y: f32, cx: &mut App| {
            let _ = panel_for_scroll.update(cx, |this, cx| {
                let max_s = (total_content_h - 120.0).max(0.0);
                this.capture_scroll_y = (this.capture_scroll_y + delta_y).clamp(0.0, max_s);
                cx.notify();
            });
        });

        let canvas_el = DebuggerWaveformCanvas {
            id: "dbg-waveform-canvas".into(),
            viewport: self.waveform_viewport.clone(),
            wave: self.state.last_waveform.clone(),
            rows: Arc::new(canvas_rows),
            scroll_y,
            cycle_mode: waveform_cycle_mode,
            interaction: self.canvas_interaction.clone(),
            on_change,
            on_user_pan,
            on_select_row,
            on_scroll_y,
        };

        let waiting_overlay = (!has_wave).then(|| {
            let (title, subtitle) = if !has_core {
                (
                    "Connect to a Board",
                    "Connect to an Alchitry board with debugging enabled above to capture waveforms. You can set triggers and radices on the left.",
                )
            } else if is_streaming_active {
                (
                    "Streaming Live…",
                    "Waiting for streamed samples from the FPGA, or click Stop above.",
                )
            } else if is_running {
                (
                    "Armed — Waiting for Trigger",
                    "Waiting for the trigger condition on the FPGA, or click Force Trigger or Cancel above.",
                )
            } else {
                (
                    "Ready to Capture",
                    "Configure trigger conditions or disable unused signals on the left to reclaim BRAM depth, then click Arm.",
                )
            };
            div()
                .id("dbg-waveform-empty-overlay")
                .test_support()
                .absolute()
                .top(px(DEBUGGER_RULER_HEIGHT_PX))
                .left_0()
                .right_0()
                .bottom_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.background.alpha(0.75))
                .p_4()
                .child(
                    div()
                        .max_w(px(360.))
                        .p_4()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.popover)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1p5()
                        .child(div().text_sm().font_semibold().child(title))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(subtitle),
                        ),
                )
        });

        let waveform_pane = div()
            .id("dbg-capture-waveform-pane")
            .test_support()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(canvas_el)
            .children(waiting_overlay);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(row1)
            .children(mismatch_banner)
            .children(clock_freq_warning)
            .child(row2)
            .child(
                div().flex_1().min_h_0().w_full().overflow_hidden().child(
                    h_resizable("dbg-capture-split")
                        .with_state(&self.capture_split_state)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel()
                                .size(px(470.0))
                                .size_range(px(340.0)..px(820.0))
                                .child(signal_list_pane),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(240.0)..Pixels::MAX)
                                .child(waveform_pane),
                        ),
                ),
            )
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

fn build_timing_summary(last_build: Option<&BuildState>) -> Option<&TimingSummary> {
    match last_build {
        Some(
            BuildState::Succeeded {
                timing: Some(t), ..
            }
            | BuildState::Previous {
                timing: Some(t), ..
            },
        ) => Some(t),
        _ => None,
    }
}

fn resolve_selected_clock_freq_hz(
    clock_signal: &str,
    constraints: Option<&ConstraintSet>,
    native_clocks: &[NativeClockConstraint],
    top_ports: Option<&TopPorts>,
    has_native_constraint_files: bool,
    timing: Option<&TimingSummary>,
) -> Option<u64> {
    let trimmed = clock_signal.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(set) = constraints
        && let Some(hz) = resolve_clock_freq_from_constraints(trimmed, set)
    {
        return Some(hz);
    }
    if let Some(clock) = native_clocks
        .iter()
        .find(|clock| clock.port == trimmed && clock.frequency_hz > 0)
        .or_else(|| {
            native_clocks.iter().find(|clock| {
                clock.clock_name.as_deref() == Some(trimmed) && clock.frequency_hz > 0
            })
        })
    {
        return Some(clock.frequency_hz);
    }
    // If this signal is a top-level ACF pin or top-level input port without a FREQUENCY(...)
    // attribute and the project has no native constraint files or `native { ... }` blocks that
    // could declare a `create_clock` for it, do not fall back to a stale post-build timing
    // summary (e.g. after removing FREQUENCY(...) or deleting/commenting out the pin line).
    let has_native_constraints =
        has_native_constraint_files || constraints.is_some_and(|set| !set.native.is_empty());
    if !has_native_constraints {
        let is_unconstrained_acf_pin = constraints.is_some_and(|set| {
            set.pins.iter().any(|pin| {
                pin.port.to_string() == trimmed || pin.resolved_port.as_deref() == Some(trimmed)
            })
        });
        let root_name = trimmed.split(['[', '.']).next().unwrap_or(trimmed);
        let is_top_input_port = top_ports.is_some_and(|ports| {
            ports
                .get(root_name)
                .is_some_and(|port| port.direction == PortDirection::Input)
        });
        if is_unconstrained_acf_pin || is_top_input_port {
            return None;
        }
    }
    timing.and_then(|summary| resolve_clock_freq_from_timing(trimmed, summary))
}

fn format_clock_freq_hz(freq_hz: u64) -> String {
    let format_scaled = |val: f64, unit: &str| -> String {
        let rounded = (val * 100.0).round() / 100.0;
        let s = format!("{rounded:.2}");
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} {unit}")
    };
    if freq_hz >= 999_995_000 {
        format_scaled(freq_hz as f64 / 1_000_000_000.0, "GHz")
    } else if freq_hz >= 999_995 {
        format_scaled(freq_hz as f64 / 1_000_000.0, "MHz")
    } else if freq_hz >= 1_000 {
        format_scaled(freq_hz as f64 / 1_000.0, "kHz")
    } else {
        format!("{freq_hz} Hz")
    }
}

fn profile_max_probe_bits(profile: ResolvedDebugProfile) -> u32 {
    match profile {
        ResolvedDebugProfile::Simple => 255,
        ResolvedDebugProfile::Balanced => 128,
        ResolvedDebugProfile::Full => 256,
    }
}

fn trigger_rule_badge(rule: TriggerRule) -> &'static str {
    match rule {
        TriggerRule::DontCare => "—",
        TriggerRule::Low => "0",
        TriggerRule::High => "1",
        TriggerRule::Rising => "↑",
        TriggerRule::Falling => "↓",
        TriggerRule::AnyEdge => "↕",
    }
}

fn multibit_trigger_summary(row: &state::SignalRowState) -> (String, String) {
    let active_count = row.active_trigger_count();
    if active_count == 0 {
        return (
            "—".to_owned(),
            "Expand bits to set per-bit hardware triggers".to_owned(),
        );
    }

    let mut details: Vec<String> = Vec::new();
    for (bit, &rule) in row.bit_triggers.iter().enumerate() {
        if rule != TriggerRule::DontCare {
            if details.len() < 6 {
                details.push(format!(
                    "{}[{bit}]={}",
                    row.lucid_path,
                    trigger_rule_badge(rule)
                ));
            } else {
                details.push("…".to_owned());
                break;
            }
        }
    }
    let tooltip = format!("{} — click to edit per-bit triggers", details.join(", "));

    // If every bit of a <=16-bit signal has a concrete 0/1 level match, display `=0x...`.
    if row.width <= 16
        && row.bit_triggers.len() == row.width as usize
        && row
            .bit_triggers
            .iter()
            .all(|&r| matches!(r, TriggerRule::Low | TriggerRule::High))
    {
        let mut val = 0u32;
        for (bit, &rule) in row.bit_triggers.iter().enumerate() {
            if rule == TriggerRule::High {
                val |= 1u32 << bit;
            }
        }
        let hex_digits = (row.width as usize).div_ceil(4);
        return (format!("=0x{val:0hex_digits$X}"), tooltip);
    }

    (format!("{active_count}b"), tooltip)
}

fn radix_badge(radix: ValueRadix) -> &'static str {
    match radix {
        ValueRadix::Hex => "Hex",
        ValueRadix::UnsignedDec | ValueRadix::SignedDec => "Dec",
        ValueRadix::Binary => "Bin",
        ValueRadix::Ascii => "ASCII",
        ValueRadix::Analog => "Dec",
        ValueRadix::Enum => "Enum",
    }
}

/// Parses resolved Lucid array/bus dimensions such as `"[8]"` or `"[4][8]"` into
/// total bit count. Returns `Some(1)` for scalar signals (`None`), and `None` when any
/// dimension is symbolic/unresolved so parameterized buses are never misclassified as
/// 1-bit clock candidates.
fn parse_width_hint_bits(hint: Option<&str>) -> Option<u32> {
    let Some(raw) = hint else {
        return Some(1);
    };
    let mut total: u32 = 1;
    let mut found_dim = false;
    let mut rest = raw;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let close = after_open.find(']')?;
        let dim_str = after_open[..close].trim();
        let dim = dim_str.parse::<u32>().ok().filter(|&v| v > 0)?;
        total = total.saturating_mul(dim);
        found_dim = true;
        rest = &after_open[close + 1..];
    }
    found_dim.then_some(total)
}

fn collect_signal_widths(node: &SignalTreeNode, out: &mut HashMap<String, u32>) {
    for sig in &node.signals {
        if let Some(bits) = sig.width_bits {
            out.insert(sig.full_path.clone(), bits);
        }
    }
    for child in &node.children {
        collect_signal_widths(child, out);
    }
}

pub(crate) fn collect_debug_probe_paths(config: &DebugConfig) -> HashSet<String> {
    config
        .domains
        .iter()
        .flat_map(|domain| domain.signals.iter().map(|sig| sig.path.clone()))
        .collect()
}

fn default_clock_signal_from_tree(root: Option<&SignalTreeNode>) -> String {
    if let Some(root) = root {
        let candidates = collect_clock_candidates(root);
        if let Some(clk) = candidates.iter().find(|c| c.likely_clock) {
            return clk.full_path.clone();
        }
        if let Some(first) = candidates.first() {
            return first.full_path.clone();
        }
    }
    "clk".to_owned()
}

pub(crate) fn default_clock_signal_for_project(
    hierarchy: &DesignHierarchy,
    documents: &crate::services::document::DocumentStore,
) -> String {
    let tree = hierarchy
        .root
        .as_ref()
        .and_then(|root| build_signal_tree(root, "", 0, documents, hierarchy));
    default_clock_signal_from_tree(tree.as_ref())
}

fn collect_clock_candidates(node: &SignalTreeNode) -> Vec<ClockCandidate> {
    fn walk(node: &SignalTreeNode, out: &mut Vec<ClockCandidate>) {
        for sig in &node.signals {
            if sig.unsupported_reason.is_some() {
                continue;
            }
            let lower = sig.local_name.to_ascii_lowercase();
            let likely_clock = lower.contains("clk") || lower.contains("clock");
            if sig.width_bits == Some(1) || (sig.width_bits.is_none() && likely_clock) {
                out.push(ClockCandidate {
                    full_path: sig.full_path.clone(),
                    kind_label: sig.kind_label,
                    likely_clock,
                });
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

fn is_active_low_reset_name(name: &str) -> bool {
    let tokens: Vec<String> = name
        .split('_')
        .filter(|seg| !seg.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let has_reset_token = tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "rst"
                | "reset"
                | "arst"
                | "srst"
                | "rstn"
                | "resetn"
                | "arstn"
                | "srstn"
                | "nrst"
                | "nreset"
        )
    });
    if !has_reset_token {
        return false;
    }
    tokens.iter().any(|t| {
        matches!(
            t.as_str(),
            "n" | "b" | "l" | "rstn" | "resetn" | "arstn" | "srstn" | "nrst" | "nreset"
        )
    })
}

fn collect_reset_candidates(node: &SignalTreeNode) -> Vec<ResetCandidate> {
    fn walk(node: &SignalTreeNode, out: &mut Vec<ResetCandidate>) {
        for sig in &node.signals {
            if sig.unsupported_reason.is_some() || is_active_low_reset_name(&sig.local_name) {
                continue;
            }
            let lower = sig.local_name.to_ascii_lowercase();
            let likely_reset = lower.contains("rst") || lower.contains("reset");
            if sig.width_bits == Some(1) || (sig.width_bits.is_none() && likely_reset) {
                out.push(ResetCandidate {
                    full_path: sig.full_path.clone(),
                    kind_label: sig.kind_label,
                    likely_reset,
                });
            }
        }
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

fn validate_manual_probe_expr(expr: &str, tree: Option<&SignalTreeNode>) -> Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("Probe expression cannot be empty.".to_owned());
    }
    let mut depth = 0usize;
    let mut prev_dot = false;
    let mut prev_close_brack = false;
    let mut bracket_has_content: Vec<bool> = Vec::new();
    let mut saw_ident = false;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '[' => {
                if !saw_ident || prev_dot {
                    return Err(format!("Invalid probe expression `{trimmed}`."));
                }
                if let Some(has_content) = bracket_has_content.last_mut() {
                    *has_content = true;
                }
                depth += 1;
                bracket_has_content.push(false);
                prev_dot = false;
                prev_close_brack = false;
            }
            ']' => {
                if depth == 0 {
                    return Err(format!("Unmatched `]` in probe expression `{trimmed}`."));
                }
                if !bracket_has_content.pop().unwrap_or(false) {
                    return Err(format!("Empty `[]` in probe expression `{trimmed}`."));
                }
                depth -= 1;
                prev_dot = false;
                prev_close_brack = depth == 0;
            }
            '.' if depth == 0 => {
                if idx == 0 || prev_dot || idx + 1 == trimmed.len() {
                    return Err(format!("Invalid `.` in probe expression `{trimmed}`."));
                }
                prev_dot = true;
                prev_close_brack = false;
            }
            c if depth > 0 => {
                if !(c.is_ascii_alphanumeric()
                    || matches!(
                        c,
                        '_' | ':' | '+' | '-' | ' ' | '\t' | '$' | '(' | ')' | '*' | '/'
                    ))
                {
                    return Err(format!(
                        "Unsupported character `{c}` in probe slice `{trimmed}`."
                    ));
                }
                if !c.is_ascii_whitespace()
                    && let Some(has_content) = bracket_has_content.last_mut()
                {
                    *has_content = true;
                }
            }
            c if c.is_ascii_alphanumeric() || matches!(c, '_' | '$') => {
                if prev_close_brack {
                    return Err(format!(
                        "Missing `.` after `]` in probe expression `{trimmed}`."
                    ));
                }
                if (idx == 0 || prev_dot) && c.is_ascii_digit() {
                    return Err(format!(
                        "Invalid identifier segment in probe expression `{trimmed}`."
                    ));
                }
                saw_ident = true;
                prev_dot = false;
            }
            other => {
                return Err(format!(
                    "Unsupported character `{other}` in probe expression `{trimmed}`."
                ));
            }
        }
    }
    if depth != 0 || !saw_ident {
        return Err(format!("Unclosed `[` in probe expression `{trimmed}`."));
    }

    if let Some(root) = tree
        && let Some(reason) = find_unsupported_probe_reason(root, trimmed)
    {
        return Err(reason);
    }
    Ok(())
}

fn find_unsupported_probe_reason(node: &SignalTreeNode, expr: &str) -> Option<String> {
    if let Some(reason) = &node.unsupported_reason {
        let prefix_match = !node.node_id.is_empty()
            && (expr == node.node_id
                || expr.starts_with(&format!("{}.", node.node_id))
                || expr.starts_with(&format!("{}[", node.node_id)));
        let base_label = node
            .node_id
            .split('[')
            .next()
            .filter(|base| !base.is_empty() && *base != node.node_id);
        let array_match = base_label.is_some_and(|base| expr.starts_with(&format!("{base}[")));
        if prefix_match || array_match {
            return Some((*reason).to_owned());
        }
    }
    for sig in &node.signals {
        if let Some(reason) = &sig.unsupported_reason
            && (expr == sig.full_path
                || expr.starts_with(&format!("{}.", sig.full_path))
                || expr.starts_with(&format!("{}[", sig.full_path)))
        {
            return Some((*reason).to_owned());
        }
    }
    for child in &node.children {
        if let Some(reason) = find_unsupported_probe_reason(child, expr) {
            return Some(reason);
        }
    }
    None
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
        unsupported_reason: Option<&'static str>,
    },
    Signal {
        local_name: String,
        full_path: String,
        kind_label: &'static str,
        width_hint: Option<String>,
        depth: usize,
        checked: bool,
        unsupported_reason: Option<&'static str>,
    },
}

fn build_signal_tree(
    node: &HierarchyNode,
    prefix: &str,
    depth: usize,
    documents: &crate::services::document::DocumentStore,
    hierarchy: &DesignHierarchy,
) -> Option<SignalTreeNode> {
    build_signal_tree_inner(node, prefix, depth, None, documents, hierarchy)
}

fn build_signal_tree_inner(
    node: &HierarchyNode,
    prefix: &str,
    depth: usize,
    inherited_unsupported: Option<&'static str>,
    documents: &crate::services::document::DocumentStore,
    hierarchy: &DesignHierarchy,
) -> Option<SignalTreeNode> {
    if node.is_cycle || depth > MAX_HIERARCHY_DEPTH {
        return None;
    }

    let unsupported_reason = inherited_unsupported.or_else(|| {
        if node.is_generate_block && node.instance_name.contains('[') {
            Some("Tapping signals inside `generate for` loop instances is not yet supported.")
        } else if !node.is_generate_block && !node.array_dims.is_empty() {
            Some("Tapping signals inside arrayed instances is not yet supported.")
        } else {
            None
        }
    });

    let mut signals = Vec::new();
    let mut seen_local = HashSet::new();
    if !node.is_generate_block {
        let doc = node.definition.and_then(|def| documents.get(def.file));
        if let Some(doc) = doc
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
        } else if let Some(elab_sigs) = hierarchy.instance_signals(prefix) {
            collect_hierarchy_signal_leaves(elab_sigs, prefix, &mut seen_local, &mut signals);
        } else if let Some(doc) = doc
            && doc.language == Language::SystemVerilog
        {
            let sv_sigs = alchitry_project::extract_sv_module_signals(
                &doc.path,
                &doc.text,
                &node.module_name,
            );
            collect_sv_fallback_signal_leaves(&sv_sigs, prefix, &mut seen_local, &mut signals);
        }
    }
    if let Some(reason) = unsupported_reason {
        for sig in &mut signals {
            sig.unsupported_reason = Some(reason);
        }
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
        if let Some(child_node) = build_signal_tree_inner(
            child,
            &next_prefix,
            depth + 1,
            unsupported_reason,
            documents,
            hierarchy,
        ) {
            children.push(child_node);
        }
    }

    if signals.is_empty() && children.is_empty() {
        return None;
    }

    let (instance_label, module_name) = if node.is_generate_block {
        (node.instance_name.clone(), "generate".to_owned())
    } else if depth == 0 {
        (node.module_name.clone(), node.module_name.clone())
    } else if node.array_dims.is_empty() {
        (node.instance_name.clone(), node.module_name.clone())
    } else {
        (
            format!("{}[0]", node.instance_name),
            node.module_name.clone(),
        )
    };

    Some(SignalTreeNode {
        node_id: prefix.to_owned(),
        instance_label,
        module_name,
        unsupported_reason,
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
        let resolved_info = hierarchy.signal_info(prefix, &local_name);
        let resolved = hierarchy.resolved_signal_width(prefix, &local_name);
        let width_hint = match (resolved, item.raw_width.as_deref()) {
            (Some("[1]"), None) => None,
            (Some(w), _) => Some(w.to_owned()),
            (None, raw) => raw.map(str::to_owned),
        };
        let width_bits = resolved_info
            .and_then(|info| info.width_bits)
            .or_else(|| parse_width_hint_bits(width_hint.as_deref()));
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name,
                full_path,
                kind_label: item.kind_label,
                width_hint,
                width_bits,
                unsupported_reason: None,
            });
        }
    }
}

fn collect_hierarchy_signal_leaves(
    items: &[alchitry_project::HierarchySignal],
    prefix: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<SignalTreeLeaf>,
) {
    for item in items {
        let full_path = if prefix.is_empty() {
            item.name.clone()
        } else {
            format!("{prefix}.{}", item.name)
        };
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name: item.name.clone(),
                full_path,
                kind_label: item.kind_label,
                width_hint: item.width_label.clone(),
                width_bits: item.width_bits,
                unsupported_reason: None,
            });
        }
    }
}

fn collect_sv_fallback_signal_leaves(
    items: &[alchitry_project::SvSignalInfo],
    prefix: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<SignalTreeLeaf>,
) {
    for item in items {
        let full_path = if prefix.is_empty() {
            item.name.clone()
        } else {
            format!("{prefix}.{}", item.name)
        };
        if seen.insert(full_path.clone()) {
            out.push(SignalTreeLeaf {
                local_name: item.name.clone(),
                full_path,
                kind_label: item.kind.label(),
                width_hint: item.width_label.clone(),
                width_bits: item.width_bits,
                unsupported_reason: None,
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
        unsupported_reason: node.unsupported_reason,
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
            unsupported_reason: sig.unsupported_reason,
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

    use alchitry_boards::Board;
    use alchitry_build::{ClockTiming, TimingSummary};
    use alchitry_project::{FileRole, Workspace};

    use super::{
        SignalTreeLeaf, collect_module_signal_leaves, extract_lucid_module_signals,
        format_clock_freq_hz, is_active_low_reset_name, parse_width_hint_bits,
        resolve_selected_clock_freq_hz,
    };

    #[test]
    fn formats_clock_frequencies_with_clean_units() {
        assert_eq!(format_clock_freq_hz(100), "100 Hz");
        assert_eq!(format_clock_freq_hz(999), "999 Hz");
        assert_eq!(format_clock_freq_hz(500_000), "500 kHz");
        assert_eq!(format_clock_freq_hz(32_768), "32.77 kHz");
        assert_eq!(format_clock_freq_hz(999_999), "1 MHz");
        assert_eq!(format_clock_freq_hz(12_500_000), "12.5 MHz");
        assert_eq!(format_clock_freq_hz(25_175_000), "25.18 MHz");
        assert_eq!(format_clock_freq_hz(100_000_000), "100 MHz");
        assert_eq!(format_clock_freq_hz(999_999_999), "1 GHz");
        assert_eq!(format_clock_freq_hz(1_000_000_000), "1 GHz");
    }

    #[test]
    fn resolves_selected_clock_freq_from_acf_and_build_timing_without_stale_pin_fallback() {
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(Board::Au));
        ws.upsert_file(
            "source/top.luc",
            "module top (input clk, input rst_n, output clk_out) { always { clk_out = clk & rst_n } }\n",
            FileRole::Source,
        )
        .unwrap();
        ws.set_top(Some("top".to_owned()));
        ws.upsert_file(
            "constraint/alchitry.acf",
            "STANDARD(LVCMOS33) {\n    pin clk CLOCK FREQUENCY(100MHz)\n    pin rst_n RESET\n}\n",
            FileRole::Source,
        )
        .unwrap();
        let constrained = ws.constraint_set();
        let top_ports = ws.top_ports();

        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            Some(100_000_000)
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "rst_n",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            None
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            None
        );

        let timing = TimingSummary {
            clocks: vec![
                ClockTiming {
                    name: "clk".to_owned(),
                    period_ns: Some(10.0),
                    ..Default::default()
                },
                ClockTiming {
                    name: "u_pll/clk_25m".to_owned(),
                    period_ns: Some(40.0),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        // Generated PLL clock is unknown before a build, and known once timing reports it.
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "u_pll.clk_25m",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                None
            ),
            None
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "u_pll.clk_25m",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            Some(25_000_000)
        );

        // Submodule signal named `reset_cond.clk` must NOT falsely match top-level `clk`.
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "reset_cond.clk",
                Some(&constrained),
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            None
        );

        // Removing FREQUENCY(...) from an ACF pin — or deleting the pin line entirely —
        // must immediately report unknown timing rather than falling back to a stale
        // post-build timing summary when no native constraints exist.
        let mut ws_unconstrained = Workspace::new_empty();
        ws_unconstrained.set_board(Some(Board::Au));
        ws_unconstrained
            .upsert_file(
                "constraint/alchitry.acf",
                "STANDARD(LVCMOS33) {\n    pin clk CLOCK\n}\n",
                FileRole::Source,
            )
            .unwrap();
        let unconstrained = ws_unconstrained.constraint_set();
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                Some(&unconstrained),
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            None
        );
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                None,
                &[],
                top_ports.as_ref(),
                false,
                Some(&timing)
            ),
            None
        );

        // Native .xdc/.sdc `create_clock` resolves pre-build clock frequency without ACF FREQUENCY(...).
        let native_clocks =
            super::parse_native_clock_constraints("create_clock -period 12.5 [get_ports {clk}]\n");
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                None,
                &native_clocks,
                top_ports.as_ref(),
                true,
                None
            ),
            Some(80_000_000)
        );

        // When native constraint files (e.g. .xdc/.sdc) are present, post-build timing
        // can still supply the clock frequency.
        assert_eq!(
            resolve_selected_clock_freq_hz(
                "clk",
                Some(&unconstrained),
                &[],
                top_ports.as_ref(),
                true,
                Some(&timing)
            ),
            Some(100_000_000)
        );
    }

    #[test]
    fn parses_scalar_and_multidimensional_width_hints() {
        assert_eq!(parse_width_hint_bits(None), Some(1));
        assert_eq!(parse_width_hint_bits(Some("[1]")), Some(1));
        assert_eq!(parse_width_hint_bits(Some("[8]")), Some(8));
        assert_eq!(parse_width_hint_bits(Some("[4][8]")), Some(32));
        assert_eq!(parse_width_hint_bits(Some("[OUT_SIZE]")), None);
        assert_eq!(parse_width_hint_bits(Some("[4][WIDTH]")), None);
    }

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

    #[test]
    fn signal_tree_and_clock_picker_support_systemverilog_and_mixed_nesting() {
        use std::collections::HashMap;
        use std::path::PathBuf;

        use alchitry_project::Language;

        use super::{build_signal_tree, collect_clock_candidates, collect_signal_widths};
        use crate::services::document::DocumentStore;

        let leaf_luc = r#"
module leaf_luc #(
    W = 6 : W > 0
)(
    input clk,
    output val[W]
) {
    .clk(clk) {
        dff acc[W]
    }
    always {
        acc.d = acc.q + 1
        val = acc.q
    }
}
"#;
        let sub_sv = r#"
module sub_sv #(
    parameter int W = 6
) (
    input  logic         clk,
    output logic [W-1:0] y
);
    typedef struct packed {
        logic [3:0] hdr;
        logic [7:0] data;
    } pkt_t;
    pkt_t cur_pkt;
    logic div_clk;
    logic [7:0] mem [0:3];
    leaf_luc #(.W(W)) u_leaf (.clk(clk), .val(y));
    always_ff @(posedge clk) begin
        div_clk <= ~div_clk;
        cur_pkt.hdr <= y[3:0];
        cur_pkt.data <= {2'b0, y};
        mem[0] <= cur_pkt.data;
    end
endmodule
"#;
        let top_sv = r#"
module top_sv (
    input  logic       sys_clk,
    output logic [7:0] led
);
    logic [5:0] sub_y;
    sub_sv #(.W(6)) u_sub (.clk(sys_clk), .y(sub_y));
    assign led = {2'b0, sub_y};
endmodule
"#;

        let mut ws = Workspace::new_empty();
        let mut docs = DocumentStore::default();
        for (path, text, lang) in [
            ("source/leaf_luc.luc", leaf_luc, Language::Lucid),
            ("source/sub_sv.sv", sub_sv, Language::SystemVerilog),
            ("source/top_sv.sv", top_sv, Language::SystemVerilog),
        ] {
            let id = ws.upsert_file(path, text, FileRole::Source).unwrap();
            docs.insert_for_test(
                id,
                PathBuf::from(path),
                text.to_owned(),
                lang,
                FileRole::Source,
                false,
            );
        }
        ws.set_top(Some("top_sv".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let root = hierarchy.root.as_ref().expect("root");
        let tree = build_signal_tree(root, "", 0, &docs, &hierarchy).expect("signal tree");

        let mut widths = HashMap::new();
        collect_signal_widths(&tree, &mut widths);
        assert_eq!(widths.get("sys_clk"), Some(&1));
        assert_eq!(widths.get("led"), Some(&8));
        assert_eq!(widths.get("u_sub.y"), Some(&6));
        assert_eq!(widths.get("u_sub.cur_pkt"), Some(&12));
        assert_eq!(widths.get("u_sub.cur_pkt.hdr"), Some(&4));
        assert_eq!(widths.get("u_sub.cur_pkt.data"), Some(&8));
        assert_eq!(widths.get("u_sub.div_clk"), Some(&1));
        assert_eq!(widths.get("u_sub.u_leaf.acc.q"), Some(&6));
        // Unpacked array must not appear in the probeable signal tree
        assert!(!widths.contains_key("u_sub.mem"));

        let clocks = collect_clock_candidates(&tree);
        let clock_paths: Vec<&str> = clocks.iter().map(|c| c.full_path.as_str()).collect();
        assert!(clock_paths.contains(&"sys_clk"), "{clock_paths:?}");
        assert!(clock_paths.contains(&"u_sub.div_clk"), "{clock_paths:?}");
        assert!(!clock_paths.contains(&"led"), "{clock_paths:?}");
        assert!(!clock_paths.contains(&"u_sub.cur_pkt"), "{clock_paths:?}");
    }

    #[test]
    fn annotates_unsupported_arrayed_and_generate_for_nodes_supports_deep_hierarchy_and_typedef_clocks()
     {
        use std::path::PathBuf;

        use alchitry_project::Language;

        use super::{
            SignalTreeLeaf, SignalTreeNode, build_signal_tree, collect_clock_candidates,
            collect_reset_candidates, validate_manual_probe_expr,
        };
        use crate::services::document::DocumentStore;

        // 1. Deep 8-level hierarchy (exceeds previous limit of 6) + arrayed & generate-for children.
        let mut sources: Vec<(String, String)> = Vec::new();
        sources.push((
            "source/lvl8.sv".to_owned(),
            "module lvl8(input logic clk, input logic rst, output logic y); assign y = clk ^ rst; endmodule\n".to_owned(),
        ));
        for level in (1..=7).rev() {
            let next = level + 1;
            sources.push((
                format!("source/lvl{level}.sv"),
                format!(
                    "module lvl{level}(input logic clk, input logic rst, output logic y);\n\
                     lvl{next} u_l{next} (.clk(clk), .rst(rst), .y(y));\n\
                     endmodule\n"
                ),
            ));
        }
        sources.push((
            "source/top_deep.sv".to_owned(),
            r#"module top_deep (
    input  logic clk,
    input  logic rst_n,
    output logic y
);
    logic rst;
    logic y_deep;
    logic y_arr [0:1];
    logic y_loop [0:1];

    assign rst = ~rst_n;
    lvl1 u_l1 (.clk(clk), .rst(rst), .y(y_deep));
    lvl8 u_arr [0:1] (.clk(clk), .rst(rst), .y(y_arr));
    for (genvar i = 0; i < 2; i = i + 1) begin : g_loop
        lvl8 u_loop (.clk(clk), .rst(rst), .y(y_loop[i]));
    end
    assign y = y_deep ^ y_arr[0] ^ y_loop[0];
endmodule
"#
            .to_owned(),
        ));

        let mut ws = Workspace::new_empty();
        let mut docs = DocumentStore::default();
        for (path, text) in &sources {
            let id = ws.upsert_file(path, text, FileRole::Source).unwrap();
            docs.insert_for_test(
                id,
                PathBuf::from(path),
                text.clone(),
                Language::SystemVerilog,
                FileRole::Source,
                false,
            );
        }
        ws.set_top(Some("top_deep".to_owned()));

        let hierarchy = ws.design_hierarchy_with_resolved_widths();
        let root = hierarchy.root.as_ref().expect("root");
        let tree = build_signal_tree(root, "", 0, &docs, &hierarchy).expect("signal tree");

        // Depth 8 leaf is present in the signal tree!
        let mut widths = std::collections::HashMap::new();
        super::collect_signal_widths(&tree, &mut widths);
        assert_eq!(
            widths.get("u_l1.u_l2.u_l3.u_l4.u_l5.u_l6.u_l7.u_l8.y"),
            Some(&1),
            "expected 8-deep hierarchy signal to be indexed"
        );

        // Arrayed and generate-for subtrees are annotated as unsupported and excluded from
        // clock/reset candidate pickers.
        let arr_node = tree
            .children
            .iter()
            .find(|c| c.instance_label == "u_arr[0]")
            .expect("arrayed node present for inspection");
        assert!(arr_node.unsupported_reason.is_some());
        assert!(
            arr_node
                .signals
                .iter()
                .all(|s| s.unsupported_reason.is_some())
        );

        let loop_node = tree
            .children
            .iter()
            .find(|c| c.instance_label.starts_with("g_loop["))
            .expect("generate-for node present for inspection");
        assert!(loop_node.unsupported_reason.is_some());
        assert!(
            loop_node
                .children
                .iter()
                .all(|c| c.unsupported_reason.is_some())
        );

        let clocks = collect_clock_candidates(&tree);
        assert!(clocks.iter().any(|c| c.full_path == "clk"));
        assert!(!clocks.iter().any(|c| c.full_path.starts_with("u_arr[0]")));
        assert!(!clocks.iter().any(|c| c.full_path.starts_with("g_loop[")));

        // Active-high conditioned `rst` is detected; raw active-low board input `rst_n` is excluded.
        let resets = collect_reset_candidates(&tree);
        assert!(
            resets
                .iter()
                .any(|c| c.full_path == "rst" && c.likely_reset)
        );
        assert!(
            !resets.iter().any(|c| c.full_path == "rst_n"),
            "active-low rst_n must not be offered for the active-high debugger core reset"
        );
        assert!(!resets.iter().any(|c| c.full_path.starts_with("u_arr[0]")));

        // Manual probe expression validator accepts valid slices/fields and rejects syntax errors
        // or paths targeting unsupported arrayed / generate-for subtrees.
        assert!(validate_manual_probe_expr("y_deep", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("bus[7:0]", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("pkt.hdr[0 +: 4]", Some(&tree)).is_ok());
        assert!(validate_manual_probe_expr("bus[7:0", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("bad; expr", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("foo.[0]", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("foo[]", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("foo[0]bar", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("u_arr[0].y", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("u_arr[1].y", Some(&tree)).is_err());
        assert!(validate_manual_probe_expr("g_loop[0].u_loop.y", Some(&tree)).is_err());

        // Active-low reset helper matches token-bounded suffixes/prefixes without false positives.
        assert!(is_active_low_reset_name("rst_n"));
        assert!(is_active_low_reset_name("rst_n_i"));
        assert!(is_active_low_reset_name("rst_n_sync"));
        assert!(is_active_low_reset_name("rstn_in"));
        assert!(is_active_low_reset_name("sys_reset_b"));
        assert!(!is_active_low_reset_name("rst"));
        assert!(!is_active_low_reset_name("first_n"));
        assert!(!is_active_low_reset_name("burst_b"));

        // 2. Typedef'd unknown-width clock/reset candidates are still offered in CST fallback.
        let synthetic_tree = SignalTreeNode {
            node_id: String::new(),
            instance_label: "top".to_owned(),
            module_name: "top".to_owned(),
            unsupported_reason: None,
            signals: vec![
                SignalTreeLeaf {
                    local_name: "sys_clk".to_owned(),
                    full_path: "sys_clk".to_owned(),
                    kind_label: "in",
                    width_hint: Some("clk_t".to_owned()),
                    width_bits: None,
                    unsupported_reason: None,
                },
                SignalTreeLeaf {
                    local_name: "sys_rst".to_owned(),
                    full_path: "sys_rst".to_owned(),
                    kind_label: "in",
                    width_hint: Some("rst_t".to_owned()),
                    width_bits: None,
                    unsupported_reason: None,
                },
                SignalTreeLeaf {
                    local_name: "data_bus".to_owned(),
                    full_path: "data_bus".to_owned(),
                    kind_label: "in",
                    width_hint: Some("bus_t".to_owned()),
                    width_bits: None,
                    unsupported_reason: None,
                },
            ],
            children: Vec::new(),
        };
        let fallback_clocks = collect_clock_candidates(&synthetic_tree);
        assert_eq!(fallback_clocks.len(), 1);
        assert_eq!(fallback_clocks[0].full_path, "sys_clk");
        let fallback_resets = collect_reset_candidates(&synthetic_tree);
        assert_eq!(fallback_resets.len(), 1);
        assert_eq!(fallback_resets[0].full_path, "sys_rst");
    }
}
