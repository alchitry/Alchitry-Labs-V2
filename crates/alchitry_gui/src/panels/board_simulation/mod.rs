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
use alchitry_sim::{BoardBinding, BoardSnapshot, InteractiveSim, SimCommand, Simulator, stage};
use alchitry_toolchain::Toolchain;
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::project::load_saved_workspace_with_library,
    ui::{PanelToolbar, fading_tab_close_button, svg_image::ScalableSvgLayer, tab_close_button},
    workspace::WorkspaceShell,
};

use canvas::{BoardCanvas, BoardInteractionState};
use geometry::BoardVisualSpec;

const DEFAULT_TARGET_RATE_HZ: u64 = 10_000;
const UI_POLL_INTERVAL: Duration = Duration::from_millis(25);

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
    target_rate_hz: u64,
    rate_input: Entity<InputState>,
    _rate_subscription: Subscription,
    rate_valid: bool,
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
    pub(crate) fn new(
        project_path: PathBuf,
        board: Option<Board>,
        component_library: ComponentLibrary,
        simulator: Simulator,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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

        let initial_spec = BoardVisualSpec::for_board(board, None);
        let main_svg = ScalableSvgLayer::new(initial_spec.asset_path);
        let io_svg = ScalableSvgLayer::new(initial_spec.io_spec.asset_path);

        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            project_path,
            component_library,
            simulator,
            target_rate_hz: DEFAULT_TARGET_RATE_HZ,
            rate_input,
            _rate_subscription: rate_subscription,
            rate_valid: true,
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

        let io_version = binding.io.as_ref().map(|io| io.version);
        let spec = BoardVisualSpec::for_board(binding.board, io_version);
        let main_svg = ScalableSvgLayer::new(spec.asset_path);
        let io_svg = ScalableSvgLayer::new(spec.io_spec.asset_path);

        Self {
            focus_handle: cx.focus_handle(),
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            project_path: PathBuf::new(),
            component_library: ComponentLibrary::default(),
            simulator: Simulator::Icarus,
            target_rate_hz: DEFAULT_TARGET_RATE_HZ,
            rate_input,
            _rate_subscription: rate_subscription,
            rate_valid: true,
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

    pub(crate) fn reload_project(
        &mut self,
        project_path: PathBuf,
        board: Option<Board>,
        component_library: ComponentLibrary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_path = project_path;
        self.component_library = component_library;
        self.start_compile_and_run(board, window, cx);
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = self.tab_group.as_ref().and_then(WeakEntity::upgrade) {
            group.update(cx, |_, cx| cx.notify());
        }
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
        self._poll_task = Some(cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(UI_POLL_INTERVAL).await;
                let keep_going = window_handle
                    .update(cx, |_, _, cx| {
                        panel
                            .update(cx, |this, cx| {
                                if this.launch_generation != generation {
                                    return false;
                                }
                                let moved = this.interaction.borrow_mut().step_animations();
                                let mut changed = moved;
                                if let BoardSimPhase::Running {
                                    sim: Some(sim),
                                    snapshot,
                                    ..
                                } = &mut this.phase
                                {
                                    let latest = sim.snapshot();
                                    if latest != *snapshot {
                                        let status_changed = latest.running != snapshot.running
                                            || latest.crashed.is_some()
                                                != snapshot.crashed.is_some();
                                        *snapshot = latest;
                                        changed = true;
                                        if status_changed {
                                            this.notify_tab_group(cx);
                                        }
                                    }
                                } else {
                                    return false;
                                }
                                if changed {
                                    cx.notify();
                                }
                                true
                            })
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        }));
    }

    fn send_sim_command(&mut self, command: SimCommand) {
        #[cfg(test)]
        self.sent_commands.borrow_mut().push(command.clone());

        if let BoardSimPhase::Running { sim, snapshot, .. } = &mut self.phase {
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
                SimCommand::Restart => {
                    snapshot.running = true;
                    snapshot.total_cycles = 0;
                    snapshot.rate_hz = 0.0;
                    snapshot.leds = [0.0; 8];
                    if let Some(io) = snapshot.io.as_mut() {
                        *io = Default::default();
                    }
                    snapshot.crashed = None;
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

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        matches!(
            &self.phase,
            BoardSimPhase::Running { snapshot, .. } if snapshot.running
        )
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
        let rate_hz = match &self.phase {
            BoardSimPhase::Running { snapshot, .. } => snapshot.rate_hz,
            _ => 0.0,
        };
        let target_rate = self.target_rate_hz;
        let rate_valid = self.rate_valid;
        let simulator = self.simulator;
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

        let small_btn = |id: &'static str, label: &'static str| {
            Button::new(id)
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(theme.muted.alpha(0.45))
                        .foreground(theme.foreground)
                        .hover(theme.muted)
                        .hover_foreground(theme.foreground)
                        .active(theme.border),
                )
                .small()
                .label(label)
        };

        let icon_btn = |id: &'static str, icon_path: &'static str, tooltip: &'static str| {
            Button::new(id)
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(theme.muted.alpha(0.45))
                        .foreground(theme.foreground)
                        .hover(theme.muted)
                        .hover_foreground(theme.foreground)
                        .active(theme.border),
                )
                .small()
                .icon(Icon::default().path(icon_path))
                .tooltip(tooltip)
        };

        let play_pause_btn = if is_running {
            icon_btn("board-sim-pause", "alchitry/icons/pause.svg", "Pause")
                .disabled(is_compiling || is_error || is_crashed)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.send_sim_command(SimCommand::Pause);
                    this.notify_tab_group(cx);
                    cx.notify();
                }))
                .into_any_element()
        } else {
            icon_btn("board-sim-play", "alchitry/icons/play.svg", "Start")
                .disabled(is_compiling || is_error || is_crashed || !rate_valid)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.send_sim_command(SimCommand::Resume);
                    this.notify_tab_group(cx);
                    cx.notify();
                }))
                .into_any_element()
        };

        let restart_btn = icon_btn("board-sim-restart", "alchitry/icons/replay.svg", "Restart")
            .disabled(is_compiling || (!is_error && !rate_valid))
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

        let rate_readout = if is_running {
            let ratio = if target_rate > 0 {
                rate_hz / target_rate as f64
            } else {
                1.0
            };
            let color = if rate_hz > 0.0 && ratio < 0.75 {
                theme.danger
            } else if rate_hz > 0.0 && ratio < 0.90 {
                theme.warning
            } else {
                theme.foreground
            };
            Some(
                div()
                    .id("board-sim-rate-readout")
                    .test_support()
                    .text_sm()
                    .font_semibold()
                    .text_color(color)
                    .child(format!("Running at {} Hz", rate_hz.round() as u64)),
            )
        } else {
            None
        };

        PanelToolbar::new("board-sim-controller-bar")
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(play_pause_btn)
                    .child(restart_btn)
                    .child(
                        small_btn("board-sim-rebuild", "Rebuild")
                            .disabled(is_compiling)
                            .on_click(cx.listener(|this, _, window, cx| {
                                let board = this.current_board_and_io().0;
                                this.start_compile_and_run(board, window, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .ml_1()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Target Rate"),
                            )
                            .child(
                                div()
                                    .id("board-sim-rate-input")
                                    .test_support()
                                    .w(px(96.0))
                                    .rounded_sm()
                                    .when(!rate_valid, |this| {
                                        this.border_1().border_color(theme.danger)
                                    })
                                    .child(Input::new(&self.rate_input).small()),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Hz"),
                            ),
                    )
                    .child(small_btn("board-sim-backend", sim_label).dropdown_menu(
                        move |menu, window, _cx| {
                            menu.item(
                                PopupMenuItem::new("Icarus Verilog")
                                    .checked(simulator == Simulator::Icarus)
                                    .on_click(window.listener_for(&view, |this, _, window, cx| {
                                        if this.simulator != Simulator::Icarus {
                                            this.simulator = Simulator::Icarus;
                                            let board = this.current_board_and_io().0;
                                            this.start_compile_and_run(board, window, cx);
                                        }
                                    })),
                            )
                            .item(
                                PopupMenuItem::new("Verilator")
                                    .checked(simulator == Simulator::Verilator)
                                    .on_click(window.listener_for(&view, |this, _, window, cx| {
                                        if this.simulator != Simulator::Verilator {
                                            this.simulator = Simulator::Verilator;
                                            let board = this.current_board_and_io().0;
                                            this.start_compile_and_run(board, window, cx);
                                        }
                                    })),
                            )
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(rate_readout)
                    .child(
                        div()
                            .id("board-sim-board-badge")
                            .test_support()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .bg(theme.muted.alpha(0.5))
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(board_badge),
                    ),
            )
    }
}

impl Render for BoardSimulationPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let (board, io_version, has_io) = self.current_board_and_io();
        let spec = BoardVisualSpec::for_board(board, io_version);

        let body = match &self.phase {
            BoardSimPhase::Compiling { message, .. } => div()
                .id("board-sim-compiling")
                .test_support()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(theme.muted_foreground)
                .child(div().text_sm().font_semibold().child(message.clone()))
                .child(
                    div()
                        .text_sm()
                        .child("Translating design and building interactive simulation harness…"),
                )
                .into_any_element(),
            BoardSimPhase::Error { message, .. } => div()
                .id("board-sim-error")
                .test_support()
                .flex_1()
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
                                Button::new("board-sim-retry")
                                    .primary()
                                    .small()
                                    .label("Retry")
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
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .bg(theme.background)
                    .child(canvas)
                    .when(paused, |this| {
                        this.child(
                            div()
                                .id("board-sim-paused-overlay")
                                .test_support()
                                .absolute()
                                .inset_0()
                                .bg(hsla(0.0, 0.0, 0.0, 0.5))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap_3()
                                .child(
                                    div()
                                        .text_2xl()
                                        .font_semibold()
                                        .text_color(rgb(0xffffff))
                                        .child("Paused"),
                                )
                                .child(
                                    Button::new("board-sim-overlay-resume")
                                        .primary()
                                        .small()
                                        .label("Resume")
                                        .disabled(!self.rate_valid)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.send_sim_command(SimCommand::Resume);
                                            this.notify_tab_group(cx);
                                            cx.notify();
                                        })),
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
                                                Button::new("board-sim-crash-restart")
                                                    .primary()
                                                    .small()
                                                    .label("Restart")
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

        div()
            .id("board-simulation-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(self.render_controller_bar(cx))
            .child(body)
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
