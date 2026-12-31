mod canvas;
pub(crate) mod geometry;

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use alchitry_boards::{Board, ConverterVersion};
use alchitry_library::ComponentLibrary;
use alchitry_sim::{
    BoardBinding, BoardSnapshot, CaptureLimit, CaptureProgress, DEFAULT_UART_CYCLES_PER_BIT,
    InteractiveSim, MAX_UART_LOG_BYTES, SimCommand, Simulator, TestKind, TestReport, TestStatus,
    stage,
};
use alchitry_toolchain::Toolchain;
use gpui_kit::{
    base::{Disableable as _, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{
            Editor, EditorState, GutterStyle, InputEvent, InputState, RopeExt, default_context_menu,
        },
        menu::PopupMenuItem,
        resizable::{ResizableState, h_resizable, resizable_panel},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    panels::{
        editor::minimal_text_edit,
        serial_terminal::{TerminalBuffer, feed_utf8_bytes},
    },
    services::project::load_saved_workspace_with_library,
    ui::{
        LabsButtonExt, LabsDropdownMenu, SmoothEditorScroll, SmoothScrollEditor, SmoothScrollExt,
        SmoothScrollHandle, danger_button, dropdown_button, fading_tab_close_button, icon_button,
        primary_button, sash_handle_appearance, secondary_button, secondary_icon_button,
        svg_image::ScalableSvgLayer, tab_close_button, text_input, toggle_button,
    },
    workspace::WorkspaceShell,
};

use canvas::{BoardCanvas, BoardInteractionState};
use geometry::BoardVisualSpec;

const DEFAULT_TARGET_RATE_HZ: u64 = 10_000;
const DEFAULT_CAPTURE_SECONDS: f64 = 1.0;
const MAX_CAPTURE_SECONDS: f64 = 3_600.0;
const CAPTURE_SECOND_PRESETS: &[f64] = &[0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureStatusTone {
    InProgress,
    Success,
    Error,
}

actions!(alchitry_board_simulation, [ClearBoardSimUart]);

struct BoardSimInputs {
    rate_input: Entity<InputState>,
    rate_subscription: Subscription,
    capture_seconds_input: Entity<InputState>,
    capture_seconds_subscription: Subscription,
    uart_editor: Entity<EditorState>,
    uart_smooth_scroll: SmoothEditorScroll,
    uart_keystroke_interceptor: Subscription,
    uart_cpb_input: Entity<InputState>,
    uart_cpb_subscription: Subscription,
    blur_subscription: Subscription,
}

#[allow(clippy::large_enum_variant)]
enum BoardSimPhase {
    Compiling {
        board: Option<Board>,
        message: String,
    },
    Running {
        sim: Option<InteractiveSim>,
        binding: BoardBinding,
        snapshot: BoardSnapshot,
    },
    Error {
        board: Option<Board>,
        message: String,
    },
}

pub(crate) struct BoardSimulationPanel {
    focus_handle: FocusHandle,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    project_path: PathBuf,
    component_library: ComponentLibrary,
    simulator: Simulator,
    toolbar_scroll: SmoothScrollHandle,
    target_rate_hz: u64,
    ungoverned: bool,
    rate_input: Entity<InputState>,
    _rate_subscription: Subscription,
    rate_valid: bool,
    uart_open: bool,
    uart_resizable: Entity<ResizableState>,
    uart_editor: Entity<EditorState>,
    uart_smooth_scroll: SmoothEditorScroll,
    _uart_keystroke_interceptor: Subscription,
    uart_buffer: TerminalBuffer,
    uart_pending_utf8: Vec<u8>,
    uart_fed_bytes: usize,
    uart_needs_sync: bool,
    uart_cpb: u32,
    uart_cpb_input: Entity<InputState>,
    _uart_cpb_subscription: Subscription,
    uart_cpb_valid: bool,
    uart_seen_bytes: usize,
    capture_seconds: f64,
    capture_seconds_input: Entity<InputState>,
    _capture_seconds_subscription: Subscription,
    capture_seconds_valid: bool,
    capture_counter: u64,
    capturing_wave: bool,
    last_handled_capture_id: u64,
    capture_status: Option<(String, CaptureStatusTone)>,
    keyboard_buttons_held: [bool; 5],
    keyboard_reset_held: bool,
    _blur_subscription: Subscription,
    phase: BoardSimPhase,
    interaction: Rc<RefCell<BoardInteractionState>>,
    main_svg: ScalableSvgLayer,
    io_svg: ScalableSvgLayer,
    launch_generation: u64,
    latest_launch_generation: Arc<AtomicU64>,
    _poll_task: Option<Task<()>>,
    #[cfg(test)]
    pub(crate) sent_commands: Rc<RefCell<Vec<SimCommand>>>,
}

impl EventEmitter<PanelEvent> for BoardSimulationPanel {}

impl Focusable for BoardSimulationPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for BoardSimulationPanel {
    fn panel_name(&self) -> &'static str {
        "BoardSimulationPanel"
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

impl Panel for BoardSimulationPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let entity_id = cx.entity_id();
        let close_visible = self.title_hovered.get();
        let shell = self.shell.clone();

        let status_dot = match &self.phase {
            BoardSimPhase::Compiling { .. } => Some(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(theme.primary)
                    .with_animation(
                        ("board-sim-compiling-pulse", entity_id),
                        Animation::new(Duration::from_millis(1200))
                            .repeat()
                            .with_easing(|t| (1.0 - (t * std::f32::consts::TAU).cos()) / 2.0),
                        |dot, t| dot.opacity(0.3 + 0.7 * t),
                    )
                    .into_any_element(),
            ),
            BoardSimPhase::Running { snapshot, .. } => {
                let color = if snapshot.crashed.is_some() {
                    theme.danger
                } else if snapshot.running {
                    theme.success
                } else {
                    theme.warning
                };
                Some(
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .bg(color)
                        .into_any_element(),
                )
            }
            BoardSimPhase::Error { .. } => Some(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(theme.danger)
                    .into_any_element(),
            ),
        };

        div()
            .id("board-simulation-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.45))
            .children(status_dot)
            .child("Board Simulator")
            .child(fading_tab_close_button(
                ("board-sim-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-board-sim-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_board_simulation_panel(entity_id, window, cx);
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

impl BoardSimulationPanel {
    fn build_inputs(
        focus_handle: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> BoardSimInputs {
        let rate_input = cx.new(|cx| InputState::new(window, cx).placeholder("Hz"));
        rate_input.update(cx, |input, cx| {
            input.set_value(DEFAULT_TARGET_RATE_HZ.to_string(), window, cx);
        });
        let rate_subscription = cx.subscribe_in(
            &rate_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let raw = input.read(cx).value().trim().to_owned();
                    match raw.parse::<u64>().ok().filter(|&hz| hz >= 1) {
                        Some(hz) => {
                            this.rate_valid = true;
                            if this.target_rate_hz != hz {
                                this.target_rate_hz = hz;
                                this.send_sim_command(SimCommand::SetRate(hz));
                            }
                        }
                        None => {
                            this.rate_valid = false;
                        }
                    }
                    cx.notify();
                }
            },
        );

        let capture_seconds_input = cx.new(|cx| InputState::new(window, cx).placeholder("sec"));
        capture_seconds_input.update(cx, |input, cx| {
            input.set_value(format_capture_seconds(DEFAULT_CAPTURE_SECONDS), window, cx);
        });
        let capture_seconds_subscription = cx.subscribe_in(
            &capture_seconds_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let raw = input.read(cx).value().to_owned();
                    match parse_capture_seconds(&raw) {
                        Some(secs) => {
                            this.capture_seconds_valid = true;
                            this.capture_seconds = secs;
                        }
                        None => {
                            this.capture_seconds_valid = false;
                        }
                    }
                    cx.notify();
                }
            },
        );

        let uart_editor = cx.new(|cx| {
            let mut editor = EditorState::new(window, cx)
                .searchable(false)
                .line_number(false)
                .soft_wrap(true)
                .default_value("");
            editor.set_readonly(true, cx);
            editor
        });
        let uart_smooth_scroll = SmoothEditorScroll::new(&uart_editor);
        let panel_window_id = window.window_handle().window_id();
        let panel_for_uart_keys = cx.entity().downgrade();
        let uart_keystroke_interceptor = cx.intercept_keystrokes(move |event, event_window, cx| {
            if event_window.window_handle().window_id() != panel_window_id {
                return;
            }
            let handled = panel_for_uart_keys
                .update(cx, |this, cx| {
                    this.handle_uart_keystroke(&event.keystroke, event_window, cx)
                })
                .unwrap_or(false);
            if handled {
                cx.stop_propagation();
            }
        });

        let uart_cpb_input = cx.new(|cx| InputState::new(window, cx).placeholder("cyc/bit"));
        uart_cpb_input.update(cx, |input, cx| {
            input.set_value(DEFAULT_UART_CYCLES_PER_BIT.to_string(), window, cx);
        });
        let uart_cpb_subscription = cx.subscribe_in(
            &uart_cpb_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let raw = input.read(cx).value().trim().to_owned();
                    match raw.parse::<u32>().ok().filter(|&cpb| cpb >= 1) {
                        Some(cpb) => {
                            this.uart_cpb_valid = true;
                            if this.uart_cpb != cpb {
                                this.uart_cpb = cpb;
                                this.send_sim_command(SimCommand::SetUartCyclesPerBit(cpb));
                            }
                        }
                        None => {
                            this.uart_cpb_valid = false;
                        }
                    }
                    cx.notify();
                }
            },
        );

        let blur_subscription = cx.on_blur(focus_handle, window, |this, _, cx| {
            this.release_keyboard_buttons(cx);
        });

        BoardSimInputs {
            rate_input,
            rate_subscription,
            capture_seconds_input,
            capture_seconds_subscription,
            uart_editor,
            uart_smooth_scroll,
            uart_keystroke_interceptor,
            uart_cpb_input,
            uart_cpb_subscription,
            blur_subscription,
        }
    }

    pub(crate) fn new(
        project_path: PathBuf,
        board: Option<Board>,
        component_library: ComponentLibrary,
        simulator: Simulator,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let inputs = Self::build_inputs(&focus_handle, window, cx);
        let uart_resizable = cx.new(|_| ResizableState::default());

        let initial_spec = BoardVisualSpec::for_board(board, None);
        let main_svg = ScalableSvgLayer::new(initial_spec.asset_path);
        let io_svg = ScalableSvgLayer::new(initial_spec.io_spec.asset_path);

        let mut panel = Self {
            focus_handle,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            project_path,
            component_library,
            simulator,
            toolbar_scroll: SmoothScrollHandle::default(),
            target_rate_hz: DEFAULT_TARGET_RATE_HZ,
            ungoverned: false,
            rate_input: inputs.rate_input,
            _rate_subscription: inputs.rate_subscription,
            rate_valid: true,
            uart_open: false,
            uart_resizable,
            uart_editor: inputs.uart_editor,
            uart_smooth_scroll: inputs.uart_smooth_scroll,
            _uart_keystroke_interceptor: inputs.uart_keystroke_interceptor,
            uart_buffer: TerminalBuffer::default(),
            uart_pending_utf8: Vec::new(),
            uart_fed_bytes: 0,
            uart_needs_sync: false,
            uart_cpb: DEFAULT_UART_CYCLES_PER_BIT,
            uart_cpb_input: inputs.uart_cpb_input,
            _uart_cpb_subscription: inputs.uart_cpb_subscription,
            uart_cpb_valid: true,
            uart_seen_bytes: 0,
            capture_seconds: DEFAULT_CAPTURE_SECONDS,
            capture_seconds_input: inputs.capture_seconds_input,
            _capture_seconds_subscription: inputs.capture_seconds_subscription,
            capture_seconds_valid: true,
            capture_counter: 0,
            capturing_wave: false,
            last_handled_capture_id: 0,
            capture_status: None,
            keyboard_buttons_held: [false; 5],
            keyboard_reset_held: false,
            _blur_subscription: inputs.blur_subscription,
            phase: BoardSimPhase::Compiling {
                board,
                message: "Preparing interactive simulation…".to_owned(),
            },
            interaction: Rc::new(RefCell::new(BoardInteractionState::default())),
            main_svg,
            io_svg,
            launch_generation: 0,
            latest_launch_generation: Arc::new(AtomicU64::new(0)),
            _poll_task: None,
            #[cfg(test)]
            sent_commands: Rc::new(RefCell::new(Vec::new())),
        };
        panel.start_compile_and_run(board, window, cx);
        panel
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        binding: BoardBinding,
        initial_snapshot: BoardSnapshot,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let inputs = Self::build_inputs(&focus_handle, window, cx);
        let uart_resizable = cx.new(|_| ResizableState::default());

        let mut uart_buffer = TerminalBuffer::default();
        let mut uart_pending_utf8 = Vec::new();
        let uart_fed_bytes = initial_snapshot.uart_rx_bytes.len();
        if uart_fed_bytes > 0 {
            feed_utf8_bytes(
                &mut uart_pending_utf8,
                &mut uart_buffer,
                &initial_snapshot.uart_rx_bytes,
            );
        }

        let io_version = binding.io.as_ref().map(|io| io.version);
        let spec = BoardVisualSpec::for_board(binding.board, io_version);
        let main_svg = ScalableSvgLayer::new(spec.asset_path);
        let io_svg = ScalableSvgLayer::new(spec.io_spec.asset_path);

        Self {
            focus_handle,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            project_path: PathBuf::new(),
            component_library: ComponentLibrary::default(),
            simulator: Simulator::Icarus,
            toolbar_scroll: SmoothScrollHandle::default(),
            target_rate_hz: DEFAULT_TARGET_RATE_HZ,
            ungoverned: false,
            rate_input: inputs.rate_input,
            _rate_subscription: inputs.rate_subscription,
            rate_valid: true,
            uart_open: false,
            uart_resizable,
            uart_editor: inputs.uart_editor,
            uart_smooth_scroll: inputs.uart_smooth_scroll,
            _uart_keystroke_interceptor: inputs.uart_keystroke_interceptor,
            uart_buffer,
            uart_pending_utf8,
            uart_fed_bytes,
            uart_needs_sync: uart_fed_bytes > 0,
            uart_cpb: DEFAULT_UART_CYCLES_PER_BIT,
            uart_cpb_input: inputs.uart_cpb_input,
            _uart_cpb_subscription: inputs.uart_cpb_subscription,
            uart_cpb_valid: true,
            uart_seen_bytes: 0,
            capture_seconds: DEFAULT_CAPTURE_SECONDS,
            capture_seconds_input: inputs.capture_seconds_input,
            _capture_seconds_subscription: inputs.capture_seconds_subscription,
            capture_seconds_valid: true,
            capture_counter: 0,
            capturing_wave: false,
            last_handled_capture_id: 0,
            capture_status: None,
            keyboard_buttons_held: [false; 5],
            keyboard_reset_held: false,
            _blur_subscription: inputs.blur_subscription,
            phase: BoardSimPhase::Running {
                sim: None,
                binding,
                snapshot: initial_snapshot,
            },
            interaction: Rc::new(RefCell::new(BoardInteractionState::default())),
            main_svg,
            io_svg,
            launch_generation: 0,
            latest_launch_generation: Arc::new(AtomicU64::new(0)),
            _poll_task: None,
            sent_commands: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = self.tab_group.as_ref().and_then(WeakEntity::upgrade) {
            group.update(cx, |_, cx| cx.notify());
        }
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            let _ = shell.update(cx, |_, cx| cx.notify());
        });
    }

    fn current_board_and_io(&self) -> (Option<Board>, Option<ConverterVersion>, bool) {
        match &self.phase {
            BoardSimPhase::Compiling { board, .. } | BoardSimPhase::Error { board, .. } => {
                (*board, None, false)
            }
            BoardSimPhase::Running { binding, .. } => (
                binding.board,
                binding.io.as_ref().map(|io| io.version),
                binding.io.is_some(),
            ),
        }
    }

    fn update_svg_sources(&self) {
        let (board, io_version, _) = self.current_board_and_io();
        let spec = BoardVisualSpec::for_board(board, io_version);
        self.main_svg.set_source(spec.asset_path);
        self.io_svg.set_source(spec.io_spec.asset_path);
    }

    fn any_text_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.rate_input.read(cx).focus_handle(cx).is_focused(window)
            || self
                .capture_seconds_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .uart_editor
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
            || self
                .uart_cpb_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
    }

    fn release_keyboard_buttons(&mut self, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.keyboard_reset_held {
            self.keyboard_reset_held = false;
            self.interaction.borrow_mut().reset_pressed = false;
            self.send_sim_command(SimCommand::Reset(false));
            changed = true;
        }
        for idx in 0..5 {
            if self.keyboard_buttons_held[idx] {
                self.keyboard_buttons_held[idx] = false;
                self.interaction.borrow_mut().buttons_pressed[idx] = false;
                self.send_sim_command(SimCommand::Button(idx, false));
                changed = true;
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.any_text_input_focused(window, cx) {
            return;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        let (has_io, is_running, is_crashed) = match &self.phase {
            BoardSimPhase::Running {
                binding, snapshot, ..
            } => (
                binding.io.is_some(),
                snapshot.running,
                snapshot.crashed.is_some(),
            ),
            _ => return,
        };
        if is_crashed {
            return;
        }

        let key = event.keystroke.key.as_str();

        // Io 5-way pushbuttons: 0=Up, 1=Center, 2=Down, 3=Left, 4=Right.
        if has_io && let Some(idx) = io_button_for_key(key) {
            if !self.keyboard_buttons_held[idx] {
                self.keyboard_buttons_held[idx] = true;
                self.interaction.borrow_mut().buttons_pressed[idx] = true;
                self.send_sim_command(SimCommand::Button(idx, true));
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // `R` presses the physical Reset button momentarily.
        if key.eq_ignore_ascii_case("r") {
            if !self.keyboard_reset_held {
                self.keyboard_reset_held = true;
                self.interaction.borrow_mut().reset_pressed = true;
                self.send_sim_command(SimCommand::Reset(true));
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // `P` toggles Pause / Resume.
        if key.eq_ignore_ascii_case("p") {
            if !event.is_held {
                if is_running {
                    self.send_sim_command(SimCommand::Pause);
                } else if self.rate_valid {
                    self.send_sim_command(SimCommand::Resume);
                }
                self.notify_tab_group(cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // `.` triggers +1 cycle single-step while paused.
        if key == "." || event.keystroke.key_char.as_deref() == Some(".") {
            if !is_running {
                self.send_sim_command(SimCommand::Step(1));
                cx.notify();
            }
            cx.stop_propagation();
        }
    }

    fn handle_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if let Some(idx) = io_button_for_key(key)
            && self.keyboard_buttons_held[idx]
        {
            self.keyboard_buttons_held[idx] = false;
            self.interaction.borrow_mut().buttons_pressed[idx] = false;
            self.send_sim_command(SimCommand::Button(idx, false));
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if key.eq_ignore_ascii_case("r") && self.keyboard_reset_held {
            self.keyboard_reset_held = false;
            self.interaction.borrow_mut().reset_pressed = false;
            self.send_sim_command(SimCommand::Reset(false));
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn can_send_uart(&self) -> bool {
        matches!(
            &self.phase,
            BoardSimPhase::Running {
                binding,
                snapshot,
                ..
            } if snapshot.crashed.is_none()
                && binding.uart.as_ref().is_some_and(|u| u.rx.is_some())
        )
    }

    fn send_uart_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() || !self.can_send_uart() {
            return;
        }
        self.send_sim_command(SimCommand::SendUart(bytes));
        cx.notify();
    }

    fn handle_uart_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.uart_open
            || !self.can_send_uart()
            || !self
                .uart_editor
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        {
            return false;
        }
        if is_paste_keystroke(keystroke) {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                let normalized = text.replace("\r\n", "\n");
                if !normalized.is_empty() {
                    self.send_uart_bytes(normalized.into_bytes(), cx);
                }
            }
            return true;
        }
        if let Some(bytes) = uart_bytes_for_keystroke(keystroke) {
            self.send_uart_bytes(bytes, cx);
            return true;
        }
        false
    }

    fn stop_uart_key_propagation(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_send_uart() {
            return;
        }
        if is_paste_keystroke(&event.keystroke)
            || uart_bytes_for_keystroke(&event.keystroke).is_some()
        {
            cx.stop_propagation();
        }
    }

    fn reset_uart_buffer(&mut self) {
        self.uart_buffer.clear();
        self.uart_pending_utf8.clear();
        self.uart_fed_bytes = 0;
        self.uart_seen_bytes = 0;
        self.uart_needs_sync = true;
    }

    fn ingest_uart_bytes(&mut self, prev_bytes: &[u8], next_bytes: &[u8]) {
        if prev_bytes.len() == self.uart_fed_bytes
            && next_bytes.len() > self.uart_fed_bytes
            && next_bytes.len() < MAX_UART_LOG_BYTES
        {
            feed_utf8_bytes(
                &mut self.uart_pending_utf8,
                &mut self.uart_buffer,
                &next_bytes[self.uart_fed_bytes..],
            );
            self.uart_fed_bytes = next_bytes.len();
            self.uart_needs_sync = true;
        } else if next_bytes != prev_bytes {
            self.uart_buffer.clear();
            self.uart_pending_utf8.clear();
            if !next_bytes.is_empty() {
                feed_utf8_bytes(
                    &mut self.uart_pending_utf8,
                    &mut self.uart_buffer,
                    next_bytes,
                );
            }
            self.uart_fed_bytes = next_bytes.len();
            self.uart_needs_sync = true;
        }
    }

    fn synchronize_uart_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.uart_needs_sync {
            return;
        }
        self.uart_needs_sync = false;
        let updated_text = self.uart_buffer.render_text(false);
        let current_text = self.uart_editor.read(cx).value().to_string();
        let cursor = self
            .uart_buffer
            .render_cursor_offset(false)
            .min(updated_text.len());
        if current_text != updated_text
            && let Some((range, replacement)) = minimal_text_edit(&current_text, &updated_text)
        {
            self.uart_smooth_scroll.stop();
            self.uart_editor.update(cx, |state, cx| {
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
            self.uart_smooth_scroll.stop();
            self.uart_editor.update(cx, |state, cx| {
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

    fn clear_uart_log(&mut self, cx: &mut Context<Self>) {
        if let BoardSimPhase::Running { sim, snapshot, .. } = &mut self.phase {
            if let Some(sim) = sim {
                sim.clear_uart_rx();
            }
            snapshot.uart_rx_bytes.clear();
            self.reset_uart_buffer();
            cx.notify();
        }
    }

    fn set_capture_seconds(&mut self, seconds: f64, window: &mut Window, cx: &mut Context<Self>) {
        self.capture_seconds = seconds;
        self.capture_seconds_valid = true;
        self.capture_seconds_input.update(cx, |input, cx| {
            input.set_value(format_capture_seconds(seconds), window, cx);
        });
        cx.notify();
    }

    fn capture_duration(&self) -> Option<Duration> {
        if !self.capture_seconds_valid || !self.rate_valid {
            return None;
        }
        capture_seconds_to_duration(self.capture_seconds)
    }

    fn trigger_capture_waveform(&mut self, cx: &mut Context<Self>) {
        let (can_capture, was_paused) = match &self.phase {
            BoardSimPhase::Running { snapshot, .. } => (
                snapshot.crashed.is_none() && !self.capturing_wave,
                !snapshot.running,
            ),
            _ => (false, false),
        };
        if !can_capture {
            return;
        }
        let Some(duration) = self.capture_duration() else {
            return;
        };
        self.capture_counter = self.capture_counter.wrapping_add(1);
        let seconds_label = format_capture_seconds(self.capture_seconds);
        let output_path = if let Some(parent) = self
            .project_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            parent
                .join("sim_out")
                .join("interactive")
                .join(format!("board_capture_{}.vcd", self.capture_counter))
        } else {
            std::env::temp_dir()
                .join("alchitry-interactive-captures")
                .join(format!(
                    "board_capture_{}_{}.vcd",
                    std::process::id(),
                    self.capture_counter
                ))
        };
        self.capturing_wave = true;
        self.capture_status = Some((
            format!("Capturing 0.0 / {seconds_label} s…"),
            CaptureStatusTone::InProgress,
        ));
        self.send_sim_command(SimCommand::CaptureWaveform {
            limit: CaptureLimit::Duration(duration),
            output_path,
        });
        if was_paused {
            self.send_sim_command(SimCommand::Resume);
            self.notify_tab_group(cx);
        }
        cx.notify();
    }

    fn stop_capture_waveform(&mut self, cx: &mut Context<Self>) {
        let can_stop = matches!(
            &self.phase,
            BoardSimPhase::Running { snapshot, .. } if snapshot.crashed.is_none()
        ) && self.capturing_wave;
        if !can_stop {
            return;
        }
        self.capture_status = Some((
            "Finalizing waveform capture…".to_owned(),
            CaptureStatusTone::InProgress,
        ));
        self.send_sim_command(SimCommand::StopCapture);
        cx.notify();
    }

    fn handle_snapshot_update(
        &mut self,
        latest: BoardSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let (
            changed,
            status_changed,
            completed_capture,
            active_capture,
            is_running,
            is_crashed,
            uart_update,
        ) = match &mut self.phase {
            BoardSimPhase::Running {
                binding, snapshot, ..
            } => {
                if latest == *snapshot {
                    return false;
                }
                let status_changed = latest.running != snapshot.running
                    || latest.crashed.is_some() != snapshot.crashed.is_some();
                let completed_capture = latest
                    .last_capture
                    .as_ref()
                    .filter(|cap| cap.id > self.last_handled_capture_id)
                    .map(|cap| (cap.clone(), binding.clone()));
                let active_capture = latest.active_capture.clone();
                let is_running = latest.running;
                let is_crashed = latest.crashed.is_some();
                let uart_update = (latest.uart_rx_bytes != snapshot.uart_rx_bytes)
                    .then(|| (snapshot.uart_rx_bytes.clone(), latest.uart_rx_bytes.clone()));
                *snapshot = latest;
                if self.uart_open {
                    self.uart_seen_bytes = snapshot.uart_rx_bytes.len();
                }
                (
                    true,
                    status_changed,
                    completed_capture,
                    active_capture,
                    is_running,
                    is_crashed,
                    uart_update,
                )
            }
            _ => return false,
        };

        if let Some((prev, next)) = uart_update {
            self.ingest_uart_bytes(&prev, &next);
        }

        if let Some((cap, binding)) = completed_capture {
            self.last_handled_capture_id = cap.id;
            self.capturing_wave = false;
            if let Some(error) = cap.error {
                self.capture_status =
                    Some((format!("Capture failed: {error}"), CaptureStatusTone::Error));
            } else {
                self.capture_status = Some((
                    format!("Captured {} cycles → Simulation", cap.cycles),
                    CaptureStatusTone::Success,
                ));
                let report = build_capture_report(&binding, cap.id, cap.cycles, cap.output_path);
                let shell = self.shell.clone();
                window.defer(cx, move |window, cx| {
                    let _ = shell.update(cx, |shell, cx| {
                        shell.open_captured_waveform(report, window, cx);
                    });
                });
            }
        } else if is_crashed {
            self.capturing_wave = false;
        } else if let Some(progress) = active_capture {
            self.capturing_wave = true;
            self.capture_status = Some((
                format_capture_progress(&progress, is_running),
                CaptureStatusTone::InProgress,
            ));
        }

        if status_changed {
            self.notify_tab_group(cx);
        }
        changed
    }

    fn start_compile_and_run(
        &mut self,
        board_hint: Option<Board>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.launch_generation = self.launch_generation.wrapping_add(1);
        let generation = self.launch_generation;
        self.latest_launch_generation
            .store(generation, Ordering::Release);
        self._poll_task = None;
        self.capturing_wave = false;
        self.last_handled_capture_id = 0;
        self.capture_status = None;
        self.reset_uart_buffer();
        self.keyboard_buttons_held = [false; 5];
        self.keyboard_reset_held = false;
        *self.interaction.borrow_mut() = BoardInteractionState::default();
        self.phase = BoardSimPhase::Compiling {
            board: board_hint,
            message: format!("Compiling interactive simulation ({:?})…", self.simulator),
        };
        self.update_svg_sources();
        self.notify_tab_group(cx);
        cx.notify();

        let project_path = self.project_path.clone();
        let library = self.component_library.clone();
        let simulator = self.simulator;
        let rate_hz = self.target_rate_hz;
        let latest_generation = self.latest_launch_generation.clone();
        let (tx, rx) = async_channel::bounded(1);

        thread::Builder::new()
            .name("alchitry-board-sim-build".to_owned())
            .spawn(move || {
                let Some(result) = build_and_start_interactive(
                    &project_path,
                    &library,
                    simulator,
                    rate_hz,
                    generation,
                    &latest_generation,
                ) else {
                    return;
                };
                let _ = tx.send_blocking(result);
            })
            .expect("spawn interactive simulation builder");

        let panel = cx.entity().downgrade();
        let window_handle = window.window_handle();
        cx.spawn(async move |_, cx| {
            let Ok(result) = rx.recv().await else {
                return;
            };
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = panel.update(cx, |this, cx| {
                    if this.launch_generation != generation {
                        return;
                    }
                    match result {
                        Ok((sim, binding)) => {
                            if this.ungoverned {
                                sim.send(SimCommand::SetUngoverned(true));
                            }
                            if this.uart_cpb != DEFAULT_UART_CYCLES_PER_BIT {
                                sim.send(SimCommand::SetUartCyclesPerBit(this.uart_cpb));
                            }
                            let snapshot = sim.snapshot();
                            this.phase = BoardSimPhase::Running {
                                sim: Some(sim),
                                binding,
                                snapshot,
                            };
                            this.update_svg_sources();
                            this.start_poll_loop(window, cx);
                        }
                        Err((board, message)) => {
                            this.phase = BoardSimPhase::Error {
                                board: board.or(board_hint),
                                message,
                            };
                            this.update_svg_sources();
                        }
                    }
                    this.notify_tab_group(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn start_poll_loop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let generation = self.launch_generation;
        let window_handle = window.window_handle();
        let panel = cx.entity().downgrade();
        let initial_interval = window
            .refresh_interval(cx)
            .unwrap_or(Duration::from_millis(16))
            .clamp(Duration::from_millis(6), Duration::from_millis(16));
        self._poll_task = Some(cx.spawn(async move |_, cx| {
            let mut poll_interval = initial_interval;
            let mut last_tick = std::time::Instant::now();
            loop {
                cx.background_executor().timer(poll_interval).await;
                let now = std::time::Instant::now();
                let dt_secs = now.saturating_duration_since(last_tick).as_secs_f32();
                last_tick = now;
                let next_interval = window_handle
                    .update(cx, |_, window, cx| {
                        let interval = window
                            .refresh_interval(cx)
                            .unwrap_or(Duration::from_millis(16))
                            .clamp(Duration::from_millis(6), Duration::from_millis(16));
                        let keep_going = panel
                            .update(cx, |this, cx| {
                                if this.launch_generation != generation {
                                    return false;
                                }
                                let moved =
                                    this.interaction.borrow_mut().step_animations_dt(dt_secs);
                                let mut changed = moved;
                                let latest = match &this.phase {
                                    BoardSimPhase::Running { sim: Some(sim), .. } => {
                                        Some(sim.snapshot())
                                    }
                                    _ => None,
                                };
                                let Some(latest) = latest else {
                                    return false;
                                };
                                if this.handle_snapshot_update(latest, window, cx) {
                                    changed = true;
                                }
                                if changed {
                                    cx.notify();
                                }
                                true
                            })
                            .unwrap_or(false);
                        keep_going.then_some(interval)
                    })
                    .ok()
                    .flatten();
                let Some(interval) = next_interval else {
                    break;
                };
                poll_interval = interval;
            }
        }));
    }

    fn send_sim_command(&mut self, command: SimCommand) {
        #[cfg(test)]
        self.sent_commands.borrow_mut().push(command.clone());

        if let BoardSimPhase::Running { sim, snapshot, .. } = &mut self.phase {
            let has_live_sim = sim.is_some();
            if let Some(sim) = sim {
                sim.send(command.clone());
            }
            match command {
                SimCommand::Pause => {
                    snapshot.running = false;
                    snapshot.rate_hz = 0.0;
                }
                SimCommand::Resume => {
                    if snapshot.crashed.is_none() {
                        snapshot.running = true;
                    }
                }
                SimCommand::Step(cycles) => {
                    snapshot.running = false;
                    snapshot.rate_hz = 0.0;
                    if !has_live_sim {
                        snapshot.total_cycles = snapshot.total_cycles.saturating_add(cycles);
                    }
                }
                SimCommand::Restart => {
                    snapshot.running = true;
                    snapshot.total_cycles = 0;
                    snapshot.rate_hz = 0.0;
                    snapshot.leds = [0.0; 8];
                    if let Some(io) = snapshot.io.as_mut() {
                        *io = Default::default();
                    }
                    snapshot.uart_rx_bytes.clear();
                    snapshot.active_capture = None;
                    snapshot.last_capture = None;
                    snapshot.crashed = None;
                    self.reset_uart_buffer();
                    self.capturing_wave = false;
                    self.last_handled_capture_id = 0;
                    self.capture_status = None;
                }
                _ => {}
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn visual_spec(&self) -> &'static BoardVisualSpec {
        let (board, io_version, _) = self.current_board_and_io();
        BoardVisualSpec::for_board(board, io_version)
    }

    #[cfg(test)]
    pub(crate) fn has_io_board(&self) -> bool {
        self.current_board_and_io().2
    }

    #[cfg(test)]
    pub(crate) fn main_svg_layer(&self) -> &ScalableSvgLayer {
        &self.main_svg
    }

    #[cfg(test)]
    pub(crate) fn io_svg_layer(&self) -> &ScalableSvgLayer {
        &self.io_svg
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(
            &self.phase,
            BoardSimPhase::Running { snapshot, .. } if snapshot.running
        )
    }

    #[cfg(test)]
    pub(crate) fn total_cycles(&self) -> u64 {
        match &self.phase {
            BoardSimPhase::Running { snapshot, .. } => snapshot.total_cycles,
            _ => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn uart_rx_text(&self) -> String {
        self.uart_buffer.text()
    }

    #[cfg(test)]
    pub(crate) fn uart_editor(&self) -> &Entity<EditorState> {
        &self.uart_editor
    }

    #[cfg(test)]
    pub(crate) fn capture_seconds_input(&self) -> &Entity<InputState> {
        &self.capture_seconds_input
    }

    #[cfg(test)]
    pub(crate) fn capture_status_text(&self) -> Option<&str> {
        self.capture_status.as_ref().map(|(text, _)| text.as_str())
    }

    #[cfg(test)]
    pub(crate) fn apply_test_snapshot(
        &mut self,
        next: BoardSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.handle_snapshot_update(next, window, cx) {
            cx.notify();
        }
    }

    fn render_controller_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (board, io_version, has_io) = self.current_board_and_io();
        let spec = BoardVisualSpec::for_board(board, io_version);
        let is_compiling = matches!(self.phase, BoardSimPhase::Compiling { .. });
        let is_running = matches!(
            &self.phase,
            BoardSimPhase::Running { snapshot, .. } if snapshot.running
        );
        let is_crashed = matches!(
            &self.phase,
            BoardSimPhase::Running { snapshot, .. } if snapshot.crashed.is_some()
        );
        let is_error = matches!(self.phase, BoardSimPhase::Error { .. });
        let is_paused = !is_running && !is_compiling && !is_error && !is_crashed;
        let is_live_phase = matches!(self.phase, BoardSimPhase::Running { .. });
        let (rate_hz, total_cycles, unread_uart) = match &self.phase {
            BoardSimPhase::Running { snapshot, .. } => (
                snapshot.rate_hz,
                snapshot.total_cycles,
                snapshot
                    .uart_rx_bytes
                    .len()
                    .saturating_sub(self.uart_seen_bytes),
            ),
            _ => (0.0, 0, 0),
        };
        let target_rate = self.target_rate_hz;
        let ungoverned = self.ungoverned;
        let rate_valid = self.rate_valid;
        let simulator = self.simulator;
        let capture_seconds = self.capture_seconds;
        let capture_seconds_valid = self.capture_seconds_valid;
        let capture_input_valid =
            capture_seconds_valid && capture_seconds_to_duration(capture_seconds).is_some();
        let can_start_capture = self.capture_duration().is_some();
        let capturing_wave = self.capturing_wave;
        let uart_open = self.uart_open;
        let view = cx.entity();

        let sim_label = match simulator {
            Simulator::Icarus => "Sim: Icarus",
            Simulator::Verilator => "Sim: Verilator",
        };

        let board_badge = {
            let mut label = board
                .map(|b| b.name().to_owned())
                .unwrap_or_else(|| "Generic Board".to_owned());
            if has_io {
                label.push_str(" · ");
                label.push_str(spec.io_spec.label);
            }
            label
        };

        let btn = |id: &'static str, label: String| secondary_button(id, label, cx).flex_shrink_0();

        let icon_btn = |id: &'static str, icon_path: &'static str, tooltip: &'static str| {
            secondary_icon_button(id, Icon::default().path(icon_path), tooltip, cx).flex_shrink_0()
        };

        let play_pause_btn = if is_running {
            icon_btn("board-sim-pause", "alchitry/icons/pause.svg", "Pause (P)")
                .disabled_flat(is_compiling || is_error || is_crashed)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.send_sim_command(SimCommand::Pause);
                    this.notify_tab_group(cx);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            icon_btn("board-sim-play", "alchitry/icons/play.svg", "Start (P)")
                .disabled_flat(is_compiling || is_error || is_crashed || !rate_valid)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.send_sim_command(SimCommand::Resume);
                    this.notify_tab_group(cx);
                    cx.notify();
                }))
                .into_any_element()
        };

        let restart_btn = icon_btn("board-sim-restart", "alchitry/icons/replay.svg", "Restart")
            .disabled_flat(is_compiling || (!is_error && !rate_valid))
            .on_click(cx.listener(|this, _, window, cx| {
                if matches!(this.phase, BoardSimPhase::Error { .. }) {
                    let board = this.current_board_and_io().0;
                    this.start_compile_and_run(board, window, cx);
                } else {
                    this.send_sim_command(SimCommand::Restart);
                    this.notify_tab_group(cx);
                    cx.notify();
                }
            }));

        let step_1_btn = btn("board-sim-step-1", "+1".to_owned())
            .tooltip("Step 1 cycle (.)")
            .disabled_flat(!is_paused)
            .on_click(cx.listener(|this, _, _, cx| {
                this.send_sim_command(SimCommand::Step(1));
                cx.notify();
            }));
        let step_10_btn = btn("board-sim-step-10", "+10".to_owned())
            .tooltip("Step 10 cycles")
            .disabled_flat(!is_paused)
            .on_click(cx.listener(|this, _, _, cx| {
                this.send_sim_command(SimCommand::Step(10));
                cx.notify();
            }));
        let step_100_btn = btn("board-sim-step-100", "+100".to_owned())
            .tooltip("Step 100 cycles")
            .disabled_flat(!is_paused)
            .on_click(cx.listener(|this, _, _, cx| {
                this.send_sim_command(SimCommand::Step(100));
                cx.notify();
            }));

        let capture_btn = if capturing_wave {
            danger_button("board-sim-capture-wave", "Stop Capture", cx)
                .flex_shrink_0()
                .icon(Icon::default().path("alchitry/icons/cancel.svg"))
                .tooltip("Stop waveform capture early and open captured cycles in Simulation panel")
                .disabled_flat(!is_live_phase || is_crashed)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.stop_capture_waveform(cx);
                }))
        } else {
            let capture_tooltip = if can_start_capture {
                format!(
                    "Start capturing VCD waveform for {} s and open in Simulation panel",
                    format_capture_seconds(capture_seconds)
                )
            } else {
                "Capture VCD waveform from current state and open in Simulation panel".to_owned()
            };
            btn("board-sim-capture-wave", "Capture Wave".to_owned())
                .icon(Icon::default().path("alchitry/icons/simulate.svg"))
                .tooltip(capture_tooltip)
                .disabled_flat(!is_live_phase || is_crashed || !can_start_capture)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.trigger_capture_waveform(cx);
                }))
        };

        let capture_view = view.clone();
        let capture_presets_btn = secondary_icon_button(
            "board-sim-capture-presets",
            IconName::ChevronDown,
            "Quick-select capture duration (seconds)",
            cx,
        )
        .flex_shrink_0()
        .disabled_flat(!is_live_phase || is_crashed || capturing_wave)
        .dropdown_menu(move |mut menu, window, _cx| {
            for &preset in CAPTURE_SECOND_PRESETS {
                let label = format!("{} s", format_capture_seconds(preset));
                menu = menu.item(
                    PopupMenuItem::new(label)
                        .checked(capture_seconds_valid && (capture_seconds - preset).abs() < 1e-9)
                        .on_click(window.listener_for(
                            &capture_view,
                            move |this, _, window, cx| {
                                this.set_capture_seconds(preset, window, cx);
                            },
                        )),
                );
            }
            menu
        });

        let uart_label = if !uart_open && unread_uart > 0 {
            format!("UART ({unread_uart})")
        } else {
            "UART".to_owned()
        };
        let uart_btn = toggle_button("board-sim-uart-toggle", uart_label, uart_open, cx)
            .flex_shrink_0()
            .icon(Icon::default().path("alchitry/icons/terminal.svg"))
            .tooltip("Toggle Virtual UART terminal")
            .disabled_flat(!is_live_phase)
            .on_click(cx.listener(|this, _, window, cx| {
                this.uart_open = !this.uart_open;
                if this.uart_open {
                    if let BoardSimPhase::Running { snapshot, .. } = &this.phase {
                        this.uart_seen_bytes = snapshot.uart_rx_bytes.len();
                    }
                    this.uart_editor.read(cx).focus_handle(cx).focus(window, cx);
                }
                cx.notify();
            }));

        let rate_readout = if is_running {
            let color = if ungoverned {
                theme.foreground
            } else {
                let ratio = if target_rate > 0 {
                    rate_hz / target_rate as f64
                } else {
                    1.0
                };
                if rate_hz > 0.0 && ratio < 0.75 {
                    theme.danger
                } else if rate_hz > 0.0 && ratio < 0.90 {
                    theme.warning
                } else {
                    theme.foreground
                }
            };
            Some(
                div()
                    .id("board-sim-rate-readout")
                    .test_support()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_sm()
                    .font_semibold()
                    .text_color(color)
                    .child(format!("Running at {}", format_rate_hz(rate_hz))),
            )
        } else {
            None
        };

        let cycle_readout = is_live_phase.then(|| {
            div()
                .id("board-sim-cycle-readout")
                .test_support()
                .flex_none()
                .whitespace_nowrap()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .bg(theme.muted.alpha(0.35))
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format!("Cycle {total_cycles}"))
        });

        let divider = || {
            div()
                .w(px(1.))
                .h(px(20.))
                .mx_0p5()
                .flex_none()
                .bg(theme.border)
        };

        let toolbar_content = div()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .flex_nowrap()
            .items_center()
            .justify_between()
            .gap_3()
            .px_2p5()
            .py_1p5()
            .font_family(theme.font_family.clone())
            .text_size(theme.font_size)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .flex_nowrap()
                    .items_center()
                    .gap_1p5()
                    .child(play_pause_btn)
                    .child(restart_btn)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(step_1_btn)
                            .child(step_10_btn)
                            .child(step_100_btn),
                    )
                    .child(divider())
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Target Rate"),
                            )
                            .child(
                                div()
                                    .id("board-sim-rate-input")
                                    .test_support()
                                    .flex_none()
                                    .w(px(108.0))
                                    .child(
                                        text_input(&self.rate_input)
                                            .invalid(!rate_valid && !ungoverned)
                                            .disabled(ungoverned),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Hz"),
                            )
                            .child(
                                toggle_button("board-sim-ungoverned", "Max Speed", ungoverned, cx)
                                    .flex_shrink_0()
                                    .tooltip(
                                        "Run simulation as fast as possible without a clock rate governor",
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.ungoverned = !this.ungoverned;
                                        this.send_sim_command(SimCommand::SetUngoverned(
                                            this.ungoverned,
                                        ));
                                        if !this.ungoverned {
                                            this.send_sim_command(SimCommand::SetRate(
                                                this.target_rate_hz,
                                            ));
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(divider())
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                btn("board-sim-rebuild", "Rebuild".to_owned())
                                    .disabled_flat(is_compiling)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let board = this.current_board_and_io().0;
                                        this.start_compile_and_run(board, window, cx);
                                    })),
                            )
                            .child(
                                dropdown_button("board-sim-backend", sim_label, cx)
                                    .flex_shrink_0()
                                    .dropdown_menu(move |menu, window, _cx| {
                                        menu.item(
                                            PopupMenuItem::new("Icarus Verilog")
                                                .checked(simulator == Simulator::Icarus)
                                                .on_click(window.listener_for(
                                                    &view,
                                                    |this, _, window, cx| {
                                                        if this.simulator != Simulator::Icarus {
                                                            this.simulator = Simulator::Icarus;
                                                            let board =
                                                                this.current_board_and_io().0;
                                                            this.start_compile_and_run(
                                                                board, window, cx,
                                                            );
                                                        }
                                                    },
                                                )),
                                        )
                                        .item(
                                            PopupMenuItem::new("Verilator")
                                                .checked(simulator == Simulator::Verilator)
                                                .on_click(window.listener_for(
                                                    &view,
                                                    |this, _, window, cx| {
                                                        if this.simulator != Simulator::Verilator {
                                                            this.simulator = Simulator::Verilator;
                                                            let board =
                                                                this.current_board_and_io().0;
                                                            this.start_compile_and_run(
                                                                board, window, cx,
                                                            );
                                                        }
                                                    },
                                                )),
                                        )
                                    }),
                            ),
                    )
                    .child(divider())
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(capture_btn)
                            .child(
                                div()
                                    .id("board-sim-capture-seconds-input")
                                    .test_support()
                                    .flex_none()
                                    .w(px(72.0))
                                    .child(
                                        text_input(&self.capture_seconds_input)
                                            .invalid(!capture_input_valid)
                                            .disabled(capturing_wave),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("s"),
                            )
                            .child(capture_presets_btn),
                    )
                    .child(divider())
                    .child(uart_btn),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .flex_nowrap()
                    .items_center()
                    .gap_2()
                    .children(rate_readout)
                    .children(cycle_readout)
                    .child(
                        div()
                            .id("board-sim-board-badge")
                            .test_support()
                            .flex_none()
                            .whitespace_nowrap()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.muted.alpha(0.5))
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(board_badge),
                    ),
            );

        div()
            .id("board-sim-controller-bar")
            .test_support()
            .relative()
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .flex_row()
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .id("board-sim-controller-bar-scroll")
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
    }

    fn render_uart_drawer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.uart_open {
            return None;
        }
        let BoardSimPhase::Running {
            binding, snapshot, ..
        } = &self.phase
        else {
            return None;
        };

        let theme = cx.theme().clone();
        let rx_bound = binding.uart.as_ref().and_then(|u| u.rx.as_ref());
        let tx_bound = binding.uart.as_ref().and_then(|u| u.tx.as_ref());
        let has_rx_data = !snapshot.uart_rx_bytes.is_empty();
        let cpb_valid = self.uart_cpb_valid;
        let uart_status = if snapshot.crashed.is_some() {
            Some("Simulation stopped")
        } else if rx_bound.is_none() && tx_bound.is_none() {
            Some("No UART pins bound")
        } else if rx_bound.is_none() {
            Some("usb_rx is not bound (receive only)")
        } else {
            None
        };
        let editor_state = self.uart_editor.clone();
        let editor = SmoothScrollEditor::new(
            "smooth-scroll-board-sim-uart",
            &self.uart_smooth_scroll,
            Editor::new(&self.uart_editor)
                .gutter_style(GutterStyle::default())
                .aria_label("Virtual UART terminal output")
                .size_full()
                .bordered(false)
                .appearance(false)
                .readonly(true)
                .context_menu(move |menu, _, cx| {
                    let capabilities = editor_state.read(cx).context_menu_capabilities();
                    default_context_menu(menu, capabilities)
                        .separator()
                        .menu("Clear All", Box::new(ClearBoardSimUart))
                }),
        );

        Some(
            div()
                .id("board-sim-uart-drawer")
                .test_support()
                .on_action(cx.listener(|this, _: &ClearBoardSimUart, _, cx| {
                    this.clear_uart_log(cx);
                }))
                .size_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2p5()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.title_bar)
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.foreground)
                                .child("Virtual UART"),
                        )
                        .child(
                            icon_button(
                                "board-sim-uart-close",
                                Icon::default().path("alchitry/icons/close.svg"),
                                "Hide Virtual UART",
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.uart_open = false;
                                cx.notify();
                            })),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_1p5()
                        .px_2p5()
                        .py_1()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.title_bar.alpha(0.6))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("Divider"),
                                )
                                .child(
                                    div()
                                        .id("board-sim-uart-cpb-input")
                                        .test_support()
                                        .w(px(64.0))
                                        .child(
                                            text_input(&self.uart_cpb_input)
                                                .small()
                                                .invalid(!cpb_valid),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child("cyc/bit"),
                                ),
                        )
                        .child(
                            secondary_button("board-sim-uart-clear", "Clear", cx)
                                .small()
                                .disabled_flat(!has_rx_data)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.clear_uart_log(cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .id("board-sim-uart-log")
                        .test_support()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .capture_key_down(cx.listener(Self::stop_uart_key_propagation))
                        .child(editor),
                )
                .when_some(uart_status, |this, status| {
                    this.child(
                        div()
                            .id("board-sim-uart-status")
                            .test_support()
                            .px_2p5()
                            .py_1()
                            .border_t_1()
                            .border_color(theme.border)
                            .bg(theme.title_bar.alpha(0.6))
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(status),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (_, _, has_io) = self.current_board_and_io();
        let hint = if has_io {
            "Keys: ↑↓←→ / Space = Io Buttons · R = Reset · P = Pause/Resume · . = Step +1"
        } else {
            "Keys: R = Reset · P = Pause/Resume · . = Step +1"
        };

        div()
            .id("board-sim-footer")
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .py_1()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().child(hint))
            .when_some(self.capture_status.as_ref(), |this, (msg, tone)| {
                let color = match tone {
                    CaptureStatusTone::InProgress => theme.primary,
                    CaptureStatusTone::Success => theme.success,
                    CaptureStatusTone::Error => theme.danger,
                };
                this.child(
                    div()
                        .id("board-sim-capture-status")
                        .test_support()
                        .text_color(color)
                        .child(msg.clone()),
                )
            })
    }
}

impl Render for BoardSimulationPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.uart_open {
            self.synchronize_uart_editor(window, cx);
        }
        let theme = cx.theme().clone();
        let (board, io_version, has_io) = self.current_board_and_io();
        let spec = BoardVisualSpec::for_board(board, io_version);

        let body =
            match &self.phase {
                BoardSimPhase::Compiling { message, .. } => {
                    div()
                        .id("board-sim-compiling")
                        .test_support()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .text_color(theme.muted_foreground)
                        .child(div().text_sm().font_semibold().child(message.clone()))
                        .child(div().text_sm().child(
                            "Translating design and building interactive simulation harness…",
                        ))
                        .into_any_element()
                }
                BoardSimPhase::Error { message, .. } => div()
                    .id("board-sim-error")
                    .test_support()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .p_6()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(
                        div()
                            .max_w(px(640.0))
                            .p_4()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.danger.alpha(0.5))
                            .bg(theme.danger.alpha(0.08))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(theme.danger)
                                    .child("Interactive Simulation Failed"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.foreground)
                                    .child(message.clone()),
                            )
                            .child(
                                div().flex().justify_end().mt_1().child(
                                    primary_button("board-sim-retry", "Retry", cx)
                                        .small()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            let board = this.current_board_and_io().0;
                                            this.start_compile_and_run(board, window, cx);
                                        })),
                                ),
                            ),
                    )
                    .into_any_element(),
                BoardSimPhase::Running { snapshot, .. } => {
                    let panel_entity = cx.entity().downgrade();
                    let on_command = Rc::new(move |cmd: SimCommand, cx: &mut App| {
                        let _ = panel_entity.update(cx, |this, cx| {
                            this.send_sim_command(cmd);
                            cx.notify();
                        });
                    });

                    let paused = !snapshot.running && snapshot.crashed.is_none();
                    let crashed = snapshot.crashed.clone();
                    let total_cycles = snapshot.total_cycles;
                    let canvas = BoardCanvas {
                        id: ElementId::Name("board-sim-canvas".into()),
                        spec,
                        has_io,
                        done_led: if snapshot.running { 1.0 } else { 0.4 },
                        snapshot: snapshot.clone(),
                        main_svg: self.main_svg.clone(),
                        io_svg: self.io_svg.clone(),
                        interaction: self.interaction.clone(),
                        interactive: snapshot.running,
                        on_command,
                    };

                    div()
                        .id("board-sim-stage")
                        .test_support()
                        .relative()
                        .size_full()
                        .min_w_0()
                        .min_h_0()
                        .overflow_hidden()
                        .bg(theme.background)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.focus_handle.focus(window, cx);
                            }),
                        )
                        .child(canvas)
                        .when(paused, |this| {
                            this.child(
                                div()
                                    .id("board-sim-paused-overlay")
                                    .test_support()
                                    .absolute()
                                    .top_3()
                                    .left_0()
                                    .right_0()
                                    .flex()
                                    .justify_center()
                                    .child(
                                        div()
                                            .px_3()
                                            .py_1p5()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(theme.border)
                                            .bg(theme.title_bar.alpha(0.95))
                                            .flex()
                                            .items_center()
                                            .gap_2p5()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .text_color(theme.warning)
                                                    .child("Paused"),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme.muted_foreground)
                                                    .child(format!("Cycle {total_cycles}")),
                                            )
                                            .child(
                                                primary_button(
                                                    "board-sim-overlay-resume",
                                                    "Resume",
                                                    cx,
                                                )
                                                .small()
                                                .disabled_flat(!self.rate_valid)
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.send_sim_command(SimCommand::Resume);
                                                    this.notify_tab_group(cx);
                                                    cx.notify();
                                                })),
                                            ),
                                    ),
                            )
                        })
                        .when_some(crashed, |this, crash_message| {
                            this.child(
                                div()
                                    .id("board-sim-crashed-overlay")
                                    .test_support()
                                    .absolute()
                                    .inset_0()
                                    .bg(hsla(0.0, 0.0, 0.0, 0.65))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .p_6()
                                    .child(
                                        div()
                                            .max_w(px(520.0))
                                            .p_4()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(theme.danger)
                                            .bg(theme.background)
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .text_color(theme.danger)
                                                    .child("Simulation Harness Stopped"),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(theme.muted_foreground)
                                                    .child(crash_message),
                                            )
                                            .child(
                                                div().flex().justify_end().gap_2().mt_1().child(
                                                    primary_button(
                                                        "board-sim-crash-restart",
                                                        "Restart",
                                                        cx,
                                                    )
                                                    .small()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.send_sim_command(SimCommand::Restart);
                                                        this.notify_tab_group(cx);
                                                        cx.notify();
                                                    })),
                                                ),
                                            ),
                                    ),
                            )
                        })
                        .into_any_element()
                }
            };

        let content = if let Some(uart_pane) = self.render_uart_drawer(cx) {
            h_resizable("board-sim-uart-split")
                .with_state(&self.uart_resizable)
                .with_handle_appearance(sash_handle_appearance())
                .child(resizable_panel().child(body))
                .child(
                    resizable_panel()
                        .size(px(340.0))
                        .size_range(px(240.0)..px(720.0))
                        .child(uart_pane),
                )
                .into_any_element()
        } else {
            body
        };

        div()
            .id("board-simulation-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_key_up(cx.listener(Self::handle_key_up))
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(self.render_controller_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(content),
            )
            .child(self.render_footer(cx))
    }
}

fn io_button_for_key(key: &str) -> Option<usize> {
    // Physical Io button layout in geometry.rs: 0=Up, 1=Center, 2=Down, 3=Left, 4=Right.
    match key {
        "up" => Some(0),
        "space" | "enter" => Some(1),
        "down" => Some(2),
        "left" => Some(3),
        "right" => Some(4),
        _ => None,
    }
}

fn is_paste_keystroke(keystroke: &Keystroke) -> bool {
    let mods = &keystroke.modifiers;
    let key = keystroke.key.as_str();
    if cfg!(target_os = "macos") {
        mods.platform && !mods.control && !mods.alt && !mods.shift && key.eq_ignore_ascii_case("v")
    } else {
        mods.control && !mods.platform && !mods.alt && !mods.shift && key.eq_ignore_ascii_case("v")
    }
}

fn uart_bytes_for_keystroke(keystroke: &Keystroke) -> Option<Vec<u8>> {
    let mods = &keystroke.modifiers;
    if mods.control || mods.platform {
        return None;
    }
    match keystroke.key.as_str() {
        "enter" => Some(vec![b'\n']),
        "space" => Some(vec![b' ']),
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
    }
}

fn parse_capture_seconds(raw: &str) -> Option<f64> {
    let secs = raw.trim().parse::<f64>().ok()?;
    capture_seconds_to_duration(secs).map(|_| secs)
}

fn capture_seconds_to_duration(seconds: f64) -> Option<Duration> {
    if !seconds.is_finite() || seconds <= 0.0 || seconds > MAX_CAPTURE_SECONDS {
        return None;
    }
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|duration| !duration.is_zero())
}

fn format_capture_seconds(seconds: f64) -> String {
    if seconds.fract() == 0.0 && seconds.abs() < 1e15 {
        format!("{}", seconds as i64)
    } else {
        format!("{seconds}")
    }
}

fn format_rate_hz(rate_hz: f64) -> String {
    if rate_hz >= 1_000_000.0 {
        format!("{:.2} MHz", rate_hz / 1_000_000.0)
    } else if rate_hz >= 10_000.0 {
        format!("{:.1} kHz", rate_hz / 1_000.0)
    } else {
        format!("{} Hz", rate_hz.round() as u64)
    }
}

fn format_capture_progress(progress: &CaptureProgress, running: bool) -> String {
    let elapsed_s = progress.elapsed.as_secs_f64();
    let paused_suffix = if running { "" } else { ", paused" };
    if let Some(target) = progress.target_duration {
        let target_label = format_capture_seconds(target.as_secs_f64());
        format!(
            "Capturing {elapsed_s:.1} / {target_label} s ({} cycles{paused_suffix})…",
            progress.captured_cycles
        )
    } else if let Some(target_cycles) = progress.target_cycles {
        format!(
            "Capturing {} / {target_cycles} cycles{paused_suffix}…",
            progress.captured_cycles
        )
    } else {
        format!(
            "Capturing {elapsed_s:.1} s ({} cycles{paused_suffix})…",
            progress.captured_cycles
        )
    }
}

fn build_capture_report(
    binding: &BoardBinding,
    capture_id: u64,
    cycles: u64,
    output_path: PathBuf,
) -> TestReport {
    let sim_time_ps = cycles.saturating_mul(10_000);
    TestReport {
        file: output_path.clone(),
        name: format!("Board Capture #{capture_id} ({cycles} cyc)"),
        kind: TestKind::Python,
        status: TestStatus::Passed,
        message: None,
        traceback: None,
        location: None,
        sim_time_ps,
        wall_ms: 0,
        waveform: Some(output_path),
        output: format!(
            "Captured {cycles} clock cycles ({} ns) from Interactive Board Simulator ({}).\n",
            cycles.saturating_mul(10),
            binding.top_module
        ),
        target_module: Some(binding.top_module.clone()),
        ports: binding.port_shapes(),
        name_map: None,
    }
}

fn stage_dir_lock(stage_dir: &std::path::Path) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    let mut map = LOCKS.lock().unwrap_or_else(|error| error.into_inner());
    map.entry(stage_dir.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

type InteractiveBuildOutcome = Result<(InteractiveSim, BoardBinding), (Option<Board>, String)>;

fn build_and_start_interactive(
    project_path: &std::path::Path,
    component_library: &ComponentLibrary,
    simulator: Simulator,
    rate_hz: u64,
    generation: u64,
    latest_generation: &AtomicU64,
) -> Option<InteractiveBuildOutcome> {
    if latest_generation.load(Ordering::Acquire) != generation {
        return None;
    }
    let (mut workspace, info) =
        match load_saved_workspace_with_library(project_path, component_library) {
            Ok(loaded) => loaded,
            Err(error) => return Some(Err((None, error))),
        };
    let board = info.board.or_else(|| workspace.board());
    let toolchain = match Toolchain::locate() {
        Ok(toolchain) => toolchain,
        Err(missing) => return Some(Err((board, missing.hint))),
    };
    let binding = match BoardBinding::from_project(&mut workspace) {
        Ok(binding) => binding,
        Err(error) => return Some(Err((board, error.to_string()))),
    };

    let root = info
        .path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let stage_dir = root.join("sim_out").join("interactive");
    let lock = stage_dir_lock(&stage_dir);
    let _guard = lock.lock().unwrap_or_else(|error| error.into_inner());
    if latest_generation.load(Ordering::Acquire) != generation {
        return None;
    }
    let staged = match stage(&mut workspace, stage_dir) {
        Ok(staged) => staged,
        Err(error) => return Some(Err((board, error.to_string()))),
    };
    if latest_generation.load(Ordering::Acquire) != generation {
        return None;
    }
    let sim = match InteractiveSim::start(&staged, binding.clone(), &toolchain, simulator, rate_hz)
    {
        Ok(sim) => sim,
        Err(error) => return Some(Err((board, error.to_string()))),
    };
    Some(Ok((sim, binding)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use alchitry_sim::CaptureProgress;

    use super::{
        capture_seconds_to_duration, format_capture_progress, format_capture_seconds,
        parse_capture_seconds,
    };

    #[test]
    fn parse_capture_seconds_accepts_positive_numbers_and_rejects_invalid() {
        assert_eq!(parse_capture_seconds("1"), Some(1.0));
        assert_eq!(parse_capture_seconds(" 0.25 "), Some(0.25));
        assert_eq!(parse_capture_seconds("2.5"), Some(2.5));
        assert_eq!(parse_capture_seconds("10"), Some(10.0));
        assert_eq!(parse_capture_seconds("0"), None);
        assert_eq!(parse_capture_seconds("-1"), None);
        assert_eq!(parse_capture_seconds(""), None);
        assert_eq!(parse_capture_seconds("abc"), None);
        assert_eq!(parse_capture_seconds("NaN"), None);
        assert_eq!(parse_capture_seconds("inf"), None);
        assert_eq!(parse_capture_seconds("99999"), None);
    }

    #[test]
    fn capture_seconds_to_duration_converts_and_guards_bounds() {
        assert_eq!(
            capture_seconds_to_duration(1.0),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            capture_seconds_to_duration(0.25),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            capture_seconds_to_duration(10.0),
            Some(Duration::from_secs(10))
        );
        assert_eq!(capture_seconds_to_duration(0.0), None);
        assert_eq!(capture_seconds_to_duration(-0.5), None);
        assert_eq!(capture_seconds_to_duration(1e-12), None);
        assert_eq!(capture_seconds_to_duration(1_000_000.0), None);
    }

    #[test]
    fn format_capture_seconds_omits_trailing_zero_for_integers() {
        assert_eq!(format_capture_seconds(1.0), "1");
        assert_eq!(format_capture_seconds(5.0), "5");
        assert_eq!(format_capture_seconds(0.05), "0.05");
        assert_eq!(format_capture_seconds(0.25), "0.25");
        assert_eq!(format_capture_seconds(1.5), "1.5");
    }

    #[test]
    fn format_capture_progress_renders_running_and_paused_states() {
        let progress = CaptureProgress {
            id: 1,
            captured_cycles: 32_500,
            elapsed: Duration::from_millis(3250),
            target_duration: Some(Duration::from_secs(10)),
            target_cycles: None,
        };
        assert_eq!(
            format_capture_progress(&progress, true),
            "Capturing 3.2 / 10 s (32500 cycles)…"
        );
        assert_eq!(
            format_capture_progress(&progress, false),
            "Capturing 3.2 / 10 s (32500 cycles, paused)…"
        );
    }
}
