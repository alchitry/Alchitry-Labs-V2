mod canvas;
pub(crate) mod state;

#[cfg(not(test))]
use std::thread;
use std::{
    cell::Cell,
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use alchitry_sim::{NameMap, Simulator, TestKind, TestStatus};
use alchitry_waveform::{
    LoadedWaveform, ScopeStyle, SignalRole, ValueRadix, WaveformLoadOptions, format_time_ps,
    load_waveform,
};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{
            Editor, EditorState, Input, InputEvent, InputState, TextDecoration,
            TextDecorationCollection, default_context_menu,
        },
        menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::jobs::SimulationJobConfig,
    ui::{
        SmoothEditorScroll, SmoothScrollEditor, SmoothScrollExt, SmoothScrollHandle,
        fading_tab_close_button, sash_handle_appearance, tab_close_button,
    },
    workspace::{SharedWorkspace, WorkspaceShell},
};

use canvas::{CanvasInteractionState, ROW_HEIGHT_PX, RULER_HEIGHT_PX, WaveformCanvas};
pub(crate) use state::{
    ConsoleFilter, ConsoleSeverity, SignalScopeFilter, SimulationModel, SimulationRunState,
    VisibleRow, WaveformLoadState, extract_python_test_functions, flatten_visible_rows,
};

pub(crate) const SIMULATION_PANEL_CONTEXT: &str = "SimulationPanel";

actions!(
    alchitry_simulation_panel,
    [
        SimZoomIn,
        SimZoomOut,
        SimFitWaveform,
        SimPrevEdge,
        SimNextEdge,
        SimToggleConsoleLineWrap,
        SimJumpConsoleTimestamp,
        SimOpenConsoleLocation
    ]
);

type ConsoleLineMeta = (Option<u64>, Option<(PathBuf, u32)>);

pub(crate) struct SimulationPanel {
    focus_handle: FocusHandle,
    shared: SharedWorkspace,
    shell: WeakEntity<WorkspaceShell>,
    tab_group: Option<WeakEntity<TabGroup>>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    vertical_resizable: Entity<ResizableState>,
    horizontal_resizable: Entity<ResizableState>,
    filter_input: Entity<InputState>,
    _filter_subscription: Subscription,
    canvas_interaction: Rc<RefCell<CanvasInteractionState>>,
    signal_scroll_y: f32,
    pub(crate) console_editor: Entity<EditorState>,
    console_smooth_scroll: SmoothEditorScroll,
    console_decorations: TextDecorationCollection,
    console_line_meta: Rc<RefCell<Vec<ConsoleLineMeta>>>,
    console_last_text: String,
    console_last_palette: Option<(Hsla, Hsla, Hsla, Hsla, Hsla)>,
    console_last_filter: ConsoleFilter,
    console_last_wrap: bool,
    console_last_test_key: Option<(u64, Option<usize>)>,
    test_list_scroll: SmoothScrollHandle,
    show_test_list: Option<bool>,
    console_collapsed: bool,
    loading_keys: Rc<RefCell<Vec<String>>>,
}

impl EventEmitter<PanelEvent> for SimulationPanel {}

impl Focusable for SimulationPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for SimulationPanel {
    fn panel_name(&self) -> &'static str {
        "SimulationPanel"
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

impl Panel for SimulationPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sim = self.shared.simulation.borrow();
        let running = matches!(sim.run_state, SimulationRunState::Running { .. });
        let (passed, failed, errored, _) = sim.counts();
        let has_results = !sim.tests.is_empty();
        drop(sim);

        let entity_id = cx.entity_id();
        let close_visible = self.title_hovered.get();
        let shell = self.shell.clone();

        let status_dot = if running {
            Some(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(theme.primary)
                    .with_animation(
                        ("sim-running-pulse", entity_id),
                        Animation::new(Duration::from_millis(1400))
                            .repeat()
                            .with_easing(|t| (1.0 - (t * std::f32::consts::TAU).cos()) / 2.0),
                        |dot, t| dot.opacity(0.3 + 0.7 * t),
                    )
                    .into_any_element(),
            )
        } else if has_results {
            let color = if failed > 0 || errored > 0 {
                theme.danger
            } else if passed > 0 {
                theme.success
            } else {
                theme.muted_foreground
            };
            Some(
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(color)
                    .into_any_element(),
            )
        } else {
            None
        };

        div()
            .id("simulation-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.45))
            .children(status_dot)
            .child("Simulation")
            .child(fading_tab_close_button(
                ("simulation-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-simulation-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_simulation_panel(entity_id, window, cx);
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

impl SimulationPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter signals…"));
        let filter_subscription = cx.subscribe_in(
            &filter_input,
            window,
            |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    this.shared.simulation.borrow_mut().viewport.signal_filter = text;
                    this.signal_scroll_y = 0.0;
                    cx.notify();
                }
            },
        );
        let initial_wrap = shared.simulation.borrow().console_line_wrap;
        let console_editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language("text")
                .searchable(false)
                .line_number(false)
                .folding(false)
                .indent_guides(false)
                .soft_wrap(initial_wrap)
                .active_line_only_when_focused(true)
                .scroll_beyond_last_line(Some(0));
            state.set_readonly(true, cx);
            state
        });
        let console_decorations = console_editor.update(cx, |state, cx| {
            state.create_decorations_collection(Vec::new(), cx)
        });
        let console_smooth_scroll = SmoothEditorScroll::new(&console_editor);
        let mut panel = Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            tab_group: None,
            title_hovered: Rc::new(Cell::new(false)),
            vertical_resizable: cx.new(|_| ResizableState::default()),
            horizontal_resizable: cx.new(|_| ResizableState::default()),
            filter_input,
            _filter_subscription: filter_subscription,
            canvas_interaction: Rc::new(RefCell::new(CanvasInteractionState::default())),
            signal_scroll_y: 0.0,
            console_editor,
            console_smooth_scroll,
            console_decorations,
            console_line_meta: Rc::new(RefCell::new(Vec::new())),
            console_last_text: String::new(),
            console_last_palette: None,
            console_last_filter: ConsoleFilter::All,
            console_last_wrap: initial_wrap,
            console_last_test_key: None,
            test_list_scroll: SmoothScrollHandle::default(),
            show_test_list: None,
            console_collapsed: false,
            loading_keys: Rc::new(RefCell::new(Vec::new())),
        };
        panel.ensure_selected_waveform_loading(cx);
        panel
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = self.tab_group.as_ref().and_then(WeakEntity::upgrade) {
            group.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn on_simulation_updated(&mut self, cx: &mut Context<Self>) {
        self.ensure_selected_waveform_loading(cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    pub(crate) fn select_test(&mut self, index: usize, cx: &mut Context<Self>) {
        {
            let mut sim = self.shared.simulation.borrow_mut();
            if index >= sim.tests.len() {
                return;
            }
            sim.selected_test = Some(index);
            let failure_ps = matches!(
                sim.tests[index].report.status,
                TestStatus::Failed | TestStatus::Errored
            )
            .then_some(sim.tests[index].report.sim_time_ps);
            if let WaveformLoadState::Loaded(wave) = sim.tests[index].waveform.clone() {
                sim.viewport.sync_for_waveform(&wave, failure_ps);
            }
        }
        self.signal_scroll_y = 0.0;
        self.ensure_selected_waveform_loading(cx);
        cx.notify();
    }

    /// Loads the currently selected test's FST/VCD waveform asynchronously on a background thread.
    pub(crate) fn ensure_selected_waveform_loading(&mut self, cx: &mut Context<Self>) {
        let request = {
            let sim = self.shared.simulation.borrow();
            let Some(idx) = sim.selected_test else {
                return;
            };
            let Some(entry) = sim.tests.get(idx) else {
                return;
            };
            if !matches!(entry.waveform, WaveformLoadState::Loading) {
                return;
            }
            let Some(wave_path) = entry.report.waveform.clone() else {
                return;
            };
            if self.loading_keys.borrow().contains(&entry.key) {
                return;
            }
            self.loading_keys.borrow_mut().push(entry.key.clone());
            (
                sim.run_id,
                entry.key.clone(),
                wave_path,
                entry.report.kind,
                entry.report.target_module.clone(),
                entry.report.ports.clone(),
                entry.report.name_map.clone(),
                entry.report.sim_time_ps,
            )
        };

        let (run_id, key, wave_path, kind, target_module, ports, name_map_path, sim_time_ps) =
            request;

        let load_fn = move || {
            let name_map = name_map_path
                .as_deref()
                .and_then(|path| fs::read_to_string(path).ok())
                .and_then(|text| serde_json::from_str::<NameMap>(&text).ok());
            let style = match kind {
                TestKind::Python => ScopeStyle::Dut,
                TestKind::SystemVerilog => ScopeStyle::Testbench,
            };
            load_waveform(
                &wave_path,
                &WaveformLoadOptions {
                    style,
                    target_module: target_module.as_deref(),
                    ports: &ports,
                    name_map: name_map.as_ref(),
                    sim_time_ps_hint: sim_time_ps,
                },
            )
            .map(Arc::new)
        };

        #[cfg(test)]
        {
            let result = load_fn();
            self.loading_keys.borrow_mut().retain(|k| k != &key);
            self.apply_waveform_result(run_id, &key, result);
            cx.notify();
        }

        #[cfg(not(test))]
        {
            let (tx, rx) = async_channel::bounded(1);
            thread::Builder::new()
                .name("alchitry-waveform-loader".to_owned())
                .spawn(move || {
                    let _ = tx.send_blocking(load_fn());
                })
                .expect("spawn waveform loader");

            let panel = cx.entity().downgrade();
            let loading_keys = self.loading_keys.clone();
            cx.spawn(async move |_, cx| {
                let Ok(result) = rx.recv().await else {
                    return;
                };
                let _ = panel.update(cx, |this, cx| {
                    loading_keys.borrow_mut().retain(|k| k != &key);
                    this.apply_waveform_result(run_id, &key, result);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn apply_waveform_result(
        &mut self,
        run_id: u64,
        key: &str,
        result: Result<Arc<LoadedWaveform>, String>,
    ) {
        let mut sim = self.shared.simulation.borrow_mut();
        if sim.run_id != run_id {
            return;
        }
        if let Some(pos) = sim.tests.iter().position(|e| e.key == key) {
            let is_selected = sim.selected_test == Some(pos);
            let failure_ps = matches!(
                sim.tests[pos].report.status,
                TestStatus::Failed | TestStatus::Errored
            )
            .then_some(sim.tests[pos].report.sim_time_ps);
            match result {
                Ok(wave) => {
                    sim.tests[pos].waveform = WaveformLoadState::Loaded(wave.clone());
                    if is_selected {
                        sim.viewport.sync_for_waveform(&wave, failure_ps);
                    }
                }
                Err(error) => {
                    sim.tests[pos].waveform = WaveformLoadState::Failed(error);
                }
            }
        }
    }

    fn jump_edge(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut sim = self.shared.simulation.borrow_mut();
        let Some(wave) = sim.selected_waveform().cloned() else {
            return;
        };
        let rows = flatten_visible_rows(&wave, &sim.viewport);
        let target_signal = sim
            .viewport
            .selected_signal_id
            .as_deref()
            .and_then(|id| {
                rows.iter().find_map(|row| match row {
                    VisibleRow::Signal { signal, .. } if signal.id == id => Some(signal),
                    _ => None,
                })
            })
            .or_else(|| {
                rows.iter().find_map(|row| match row {
                    VisibleRow::Signal { signal, .. } if !signal.is_clock => Some(signal),
                    _ => None,
                })
            });

        let Some(signal) = target_signal else {
            return;
        };
        let now = sim.viewport.cursor_ps.unwrap_or(0);
        let next_ps = if forward {
            signal.next_edge(now)
        } else {
            signal.prev_edge(now)
        };
        if let Some(target_ps) = next_ps {
            sim.viewport.jump_to_time(target_ps);
            drop(sim);
            cx.notify();
        }
    }

    fn defer_shell(
        &self,
        window: &mut Window,
        cx: &mut App,
        action: impl FnOnce(&mut WorkspaceShell, &mut Window, &mut Context<WorkspaceShell>) + 'static,
    ) {
        let shell = self.shell.clone();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| action(shell, window, cx));
        });
    }

    fn open_source_location(&self, path: PathBuf, line: u32, window: &mut Window, cx: &mut App) {
        self.defer_shell(window, cx, move |shell, window, cx| {
            shell.open_file_path_at_line(&path, line, window, cx);
        });
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sim = self.shared.simulation.borrow();
        let running = matches!(sim.run_state, SimulationRunState::Running { .. });
        let has_last_config = sim.last_config.is_some();
        let preferred_sim = sim.preferred_simulator;
        let test_count = sim.tests.len();
        let (passed, failed, errored, skipped) = sim.counts();
        let scope_filter = sim.viewport.scope_filter;
        let hide_static = sim.viewport.hide_static;
        let global_radix = sim.viewport.global_radix;
        let inspect_ps = sim.viewport.inspect_time_ps();
        let clock_period_ps = sim
            .selected_waveform()
            .and_then(|wave| wave.clock_period_ps);
        let delta_label = sim.viewport.delta_label(clock_period_ps);
        let has_waveform = sim.selected_waveform().is_some();
        let test_list_visible = self.show_test_list.unwrap_or(test_count > 1);
        drop(sim);

        let sim_label = match preferred_sim {
            None => "Sim: Auto",
            Some(Simulator::Icarus) => "Sim: Icarus",
            Some(Simulator::Verilator) => "Sim: Verilator",
        };
        let radix_label = match global_radix {
            None => "Radix: Auto".to_owned(),
            Some(r) => format!("Radix: {}", r.label()),
        };
        let view = cx.entity();

        let status_summary = if running {
            div()
                .id("sim-status-summary")
                .test_support()
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .bg(theme.primary.alpha(0.14))
                .text_color(theme.primary)
                .text_xs()
                .font_semibold()
                .child("Running…")
                .into_any_element()
        } else if test_count > 0 {
            let mut parts = vec![format!("{passed} passed")];
            if failed > 0 {
                parts.push(format!("{failed} failed"));
            }
            if errored > 0 {
                parts.push(format!("{errored} errored"));
            }
            if skipped > 0 {
                parts.push(format!("{skipped} skipped"));
            }
            let all_ok = failed == 0 && errored == 0;
            let color = if all_ok { theme.success } else { theme.danger };
            div()
                .id("sim-status-summary")
                .test_support()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .bg(color.alpha(0.14))
                .text_color(color)
                .text_xs()
                .font_semibold()
                .child(parts.join(" · "))
                .into_any_element()
        } else {
            div()
                .id("sim-status-summary")
                .test_support()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("No simulation run yet")
                .into_any_element()
        };

        let chip = |id: &'static str, label: &'static str, active: bool| {
            let bg = if active {
                theme.primary.alpha(0.22)
            } else {
                theme.muted.alpha(0.45)
            };
            let fg = if active {
                theme.foreground
            } else {
                theme.muted_foreground
            };
            Button::new(id)
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(bg)
                        .foreground(fg)
                        .hover(theme.muted)
                        .hover_foreground(theme.foreground)
                        .active(theme.primary.alpha(0.30)),
                )
                .xsmall()
                .label(label)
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
                .xsmall()
                .label(label)
        };

        let run_or_cancel = if running {
            Button::new("sim-panel-cancel")
                .danger()
                .xsmall()
                .label("Cancel")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.defer_shell(window, cx, |shell, _, cx| {
                        shell.cancel_job(cx);
                    });
                }))
                .into_any_element()
        } else {
            Button::new("sim-panel-run-all")
                .primary()
                .xsmall()
                .label("Run All")
                .on_click(cx.listener(|this, _, window, cx| {
                    let simulator = this.shared.simulation.borrow().preferred_simulator;
                    this.defer_shell(window, cx, move |shell, window, cx| {
                        shell.start_simulation_with_config(
                            SimulationJobConfig::all().with_simulator(simulator),
                            window,
                            cx,
                        );
                    });
                }))
                .into_any_element()
        };

        div()
            .id("simulation-header")
            .test_support()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2p5()
            .py_1p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(run_or_cancel)
                    .when(!running && has_last_config, |this| {
                        this.child(small_btn("sim-panel-rerun", "Re-run").on_click(cx.listener(
                            |this, _, window, cx| {
                                let sim = this.shared.simulation.borrow();
                                let config = sim
                                    .last_config
                                    .clone()
                                    .unwrap_or_else(SimulationJobConfig::all)
                                    .with_simulator(sim.preferred_simulator);
                                drop(sim);
                                this.defer_shell(window, cx, move |shell, window, cx| {
                                    shell.start_simulation_with_config(config, window, cx);
                                });
                            },
                        )))
                    })
                    .child(small_btn("sim-panel-simulator", sim_label).dropdown_menu({
                        let view = view.clone();
                        move |menu, window, _cx| {
                            menu.item(
                                PopupMenuItem::new("Auto (Icarus default)")
                                    .checked(preferred_sim.is_none())
                                    .on_click(window.listener_for(&view, |this, _, _, cx| {
                                        this.shared.simulation.borrow_mut().preferred_simulator =
                                            None;
                                        cx.notify();
                                    })),
                            )
                            .item(
                                PopupMenuItem::new("Icarus Verilog")
                                    .checked(preferred_sim == Some(Simulator::Icarus))
                                    .on_click(window.listener_for(&view, |this, _, _, cx| {
                                        this.shared.simulation.borrow_mut().preferred_simulator =
                                            Some(Simulator::Icarus);
                                        cx.notify();
                                    })),
                            )
                            .item(
                                PopupMenuItem::new("Verilator")
                                    .checked(preferred_sim == Some(Simulator::Verilator))
                                    .on_click(window.listener_for(&view, |this, _, _, cx| {
                                        this.shared.simulation.borrow_mut().preferred_simulator =
                                            Some(Simulator::Verilator);
                                        cx.notify();
                                    })),
                            )
                        }
                    }))
                    .when(test_count > 1, |this| {
                        this.child(
                            chip(
                                "sim-toggle-test-list",
                                if test_list_visible {
                                    "Tests ▾"
                                } else {
                                    "Tests ▸"
                                },
                                test_list_visible,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.show_test_list = Some(!test_list_visible);
                                    cx.notify();
                                },
                            )),
                        )
                    })
                    .child(status_summary),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .when(has_waveform, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .child(
                                    chip(
                                        "sim-scope-ports",
                                        SignalScopeFilter::Ports.label(),
                                        scope_filter == SignalScopeFilter::Ports,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            let mut sim = this.shared.simulation.borrow_mut();
                                            let wave = sim.selected_waveform().cloned();
                                            sim.viewport.set_scope_filter(
                                                SignalScopeFilter::Ports,
                                                wave.as_deref(),
                                            );
                                            this.signal_scroll_y = 0.0;
                                            drop(sim);
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    chip(
                                        "sim-scope-internal",
                                        SignalScopeFilter::WithInternal.label(),
                                        scope_filter == SignalScopeFilter::WithInternal,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            let mut sim = this.shared.simulation.borrow_mut();
                                            let wave = sim.selected_waveform().cloned();
                                            sim.viewport.set_scope_filter(
                                                SignalScopeFilter::WithInternal,
                                                wave.as_deref(),
                                            );
                                            this.signal_scroll_y = 0.0;
                                            drop(sim);
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    chip(
                                        "sim-scope-all",
                                        SignalScopeFilter::All.label(),
                                        scope_filter == SignalScopeFilter::All,
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            let mut sim = this.shared.simulation.borrow_mut();
                                            let wave = sim.selected_waveform().cloned();
                                            sim.viewport.set_scope_filter(
                                                SignalScopeFilter::All,
                                                wave.as_deref(),
                                            );
                                            this.signal_scroll_y = 0.0;
                                            drop(sim);
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                        .child(
                            chip("sim-hide-static", "Active only", hide_static).on_click(
                                cx.listener(|this, _, _, cx| {
                                    let mut sim = this.shared.simulation.borrow_mut();
                                    sim.viewport.hide_static = !sim.viewport.hide_static;
                                    this.signal_scroll_y = 0.0;
                                    drop(sim);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            Button::new("sim-global-radix")
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .color(theme.muted.alpha(0.45))
                                        .foreground(theme.foreground)
                                        .hover(theme.muted)
                                        .hover_foreground(theme.foreground)
                                        .active(theme.border),
                                )
                                .xsmall()
                                .label(radix_label)
                                .dropdown_menu({
                                    let view = view.clone();
                                    move |menu, window, _cx| {
                                        let mut menu = menu.item(
                                            PopupMenuItem::new("Auto (by signal)")
                                                .checked(global_radix.is_none())
                                                .on_click(window.listener_for(
                                                    &view,
                                                    |this, _, _, cx| {
                                                        this.shared
                                                            .simulation
                                                            .borrow_mut()
                                                            .viewport
                                                            .global_radix = None;
                                                        cx.notify();
                                                    },
                                                )),
                                        );
                                        for &radix in ValueRadix::ALL {
                                            menu = menu.item(
                                                PopupMenuItem::new(radix.label())
                                                    .checked(global_radix == Some(radix))
                                                    .on_click(window.listener_for(
                                                        &view,
                                                        move |this, _, _, cx| {
                                                            this.shared
                                                                .simulation
                                                                .borrow_mut()
                                                                .viewport
                                                                .global_radix = Some(radix);
                                                            cx.notify();
                                                        },
                                                    )),
                                            );
                                        }
                                        menu
                                    }
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_0p5()
                                .child(small_btn("sim-zoom-out", "−").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.shared
                                            .simulation
                                            .borrow_mut()
                                            .viewport
                                            .zoom_around(0.5, 1.45);
                                        cx.notify();
                                    },
                                )))
                                .child(small_btn("sim-zoom-in", "+").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.shared
                                            .simulation
                                            .borrow_mut()
                                            .viewport
                                            .zoom_around(0.5, 0.68);
                                        cx.notify();
                                    },
                                )))
                                .child(small_btn("sim-zoom-fit", "Fit").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.shared
                                            .simulation
                                            .borrow_mut()
                                            .viewport
                                            .fit_to_duration();
                                        cx.notify();
                                    },
                                )))
                                .child(small_btn("sim-prev-edge", "◀").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.jump_edge(false, cx);
                                    },
                                )))
                                .child(small_btn("sim-next-edge", "▶").on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.jump_edge(true, cx);
                                    },
                                ))),
                        )
                        .child(
                            div()
                                .id("sim-cursor-readout")
                                .test_support()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .bg(theme.muted.alpha(0.5))
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(format!("t {}", format_time_ps(inspect_ps)))
                                .when_some(delta_label, |this, delta| {
                                    this.child(
                                        div().text_color(theme.info).child(format!("· {delta}")),
                                    )
                                }),
                        )
                    }),
            )
    }

    fn render_test_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let sim = self.shared.simulation.borrow();
        let test_count = sim.tests.len();
        let visible = self.show_test_list.unwrap_or(test_count > 1);
        if !visible || test_count == 0 {
            return None;
        }
        let selected = sim.selected_test;
        let tests: Vec<(usize, String, String, TestStatus, u64)> = sim
            .tests
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                (
                    i,
                    entry.file_name(),
                    entry.report.name.clone(),
                    entry.report.status,
                    entry.report.sim_time_ps,
                )
            })
            .collect();
        drop(sim);

        let theme = cx.theme().clone();
        let mut last_file: Option<String> = None;
        let mut items = Vec::new();
        for (idx, file_name, test_name, status, sim_time_ps) in tests {
            if last_file.as_deref() != Some(file_name.as_str()) {
                items.push(
                    div()
                        .px_2()
                        .pt_2()
                        .pb_0p5()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(file_name.clone())
                        .into_any_element(),
                );
                last_file = Some(file_name);
            }
            let (glyph, color) = match status {
                TestStatus::Passed | TestStatus::ExpectedFailure => ("✓", theme.success),
                TestStatus::Failed => ("✕", theme.danger),
                TestStatus::Errored => ("!", theme.danger),
                TestStatus::Skipped => ("–", theme.muted_foreground),
            };
            let is_selected = selected == Some(idx);
            let bg = if is_selected {
                theme.primary.alpha(0.18)
            } else {
                transparent_black()
            };
            let hover_bg = theme.muted.alpha(0.5);
            items.push(
                div()
                    .id(("sim-test-row", idx))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(bg)
                    .hover(move |row| row.bg(hover_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_test(idx, cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .w(px(12.0))
                            .text_xs()
                            .font_semibold()
                            .text_color(color)
                            .child(glyph),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(theme.foreground)
                            .child(test_name),
                    )
                    .when(sim_time_ps > 0, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .font_family(theme.mono_font_family.clone())
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format_time_ps(sim_time_ps)),
                        )
                    })
                    .into_any_element(),
            );
        }

        Some(
            div()
                .id("sim-test-list")
                .test_support()
                .w(px(210.0))
                .flex_none()
                .h_full()
                .min_h_0()
                .border_r_1()
                .border_color(theme.border)
                .bg(theme.sidebar)
                .relative()
                .overflow_hidden()
                .child(
                    div()
                        .id("sim-test-list-scroll")
                        .size_full()
                        .flex()
                        .flex_col()
                        .px_1()
                        .pb_2()
                        .overflow_y_scroll()
                        .children(items)
                        .smooth_scroll(&self.test_list_scroll),
                )
                .vertical_scrollbar(self.test_list_scroll.scroll_handle())
                .into_any_element(),
        )
    }

    fn render_waveform_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sim = self.shared.simulation.borrow();
        let run_state = sim.run_state.clone();
        let selected_entry = sim.selected_entry().cloned();
        let viewport = sim.viewport.clone();
        drop(sim);

        let Some(entry) = selected_entry else {
            let message = match run_state {
                SimulationRunState::Running { title } => format!("{title}…"),
                SimulationRunState::Failed(error) => format!("Simulation failed: {error}"),
                SimulationRunState::Cancelled => "Simulation cancelled.".to_owned(),
                _ => "Run a Python or SystemVerilog testbench to view signals and console output."
                    .to_owned(),
            };
            return div()
                .id("sim-empty-state")
                .test_support()
                .flex()
                .size_full()
                .items_center()
                .justify_center()
                .p_4()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(message)
                .into_any_element();
        };

        let wave = match &entry.waveform {
            WaveformLoadState::Loaded(wave) => wave.clone(),
            WaveformLoadState::Loading => {
                return div()
                    .flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(format!("Loading waveform for {}…", entry.report.name))
                    .into_any_element();
            }
            WaveformLoadState::Failed(error) => {
                return div()
                    .flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .text_sm()
                    .text_color(theme.danger)
                    .child(format!("Could not load waveform: {error}"))
                    .into_any_element();
            }
            WaveformLoadState::Unavailable => {
                return div()
                    .flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No waveform file was generated for this test. Check the Console Output below.")
                    .into_any_element();
            }
        };

        let rows = Arc::new(flatten_visible_rows(&wave, &viewport));
        let total_content_h = rows.len() as f32 * ROW_HEIGHT_PX;
        let inspect_ps = viewport.inspect_time_ps();
        let scroll_y = self.signal_scroll_y;
        let view = cx.entity();

        // Build left signal/value rows aligned pixel-for-pixel with WaveformCanvas
        let mut signal_row_elements = Vec::with_capacity(rows.len());
        for (row_idx, row) in rows.iter().enumerate() {
            match row {
                VisibleRow::GroupHeader {
                    id,
                    label,
                    depth,
                    expanded,
                    signal_count,
                } => {
                    let group_id = id.clone();
                    let indent = (*depth as f32) * 12.0 + 6.0;
                    let chevron = if *expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    };
                    signal_row_elements.push(
                        div()
                            .id(("sim-group-row", row_idx))
                            .test_support()
                            .h(px(ROW_HEIGHT_PX))
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl(px(indent))
                            .pr_2()
                            .bg(theme.muted.alpha(0.32))
                            .border_b_1()
                            .border_color(theme.border.alpha(0.45))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let mut sim = this.shared.simulation.borrow_mut();
                                if !sim.viewport.expanded_groups.remove(&group_id) {
                                    sim.viewport.expanded_groups.insert(group_id.clone());
                                }
                                drop(sim);
                                cx.notify();
                            }))
                            .child(
                                Icon::new(chevron)
                                    .size(px(12.0))
                                    .text_color(theme.muted_foreground),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{signal_count}")),
                            )
                            .into_any_element(),
                    );
                }
                VisibleRow::Signal {
                    signal,
                    depth,
                    has_children,
                    expanded,
                    radix,
                } => {
                    let sig_id = signal.id.clone();
                    let sig_id_for_expand = signal.id.clone();
                    let sig_id_for_menu = signal.id.clone();
                    let indent = (*depth as f32) * 12.0 + 6.0;
                    let is_selected =
                        viewport.selected_signal_id.as_deref() == Some(signal.id.as_str());
                    let row_bg = if is_selected {
                        theme.primary.alpha(0.10)
                    } else if row_idx % 2 == 1 {
                        theme.muted.alpha(0.16)
                    } else {
                        transparent_black()
                    };
                    let (dir_glyph, dir_color) = match signal.role {
                        SignalRole::Clock => ("∿", theme.muted_foreground),
                        SignalRole::Input => ("→", theme.info),
                        SignalRole::Output => ("←", theme.primary),
                        SignalRole::InOut => ("⇄", rgb(0xb87be8).into()),
                        SignalRole::Internal => ("·", theme.success.alpha(0.85)),
                    };
                    let live_value = signal
                        .value_at(inspect_ps)
                        .map(|val| val.format(*radix, signal.signed))
                        .unwrap_or_else(|| "—".to_owned());
                    let value_has_x = signal.value_at(inspect_ps).is_some_and(|val| val.has_x());
                    let value_color = if value_has_x {
                        theme.danger
                    } else if signal.is_static && !signal.is_clock {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    };
                    let name_color = if signal.is_static && !signal.is_clock {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    };
                    let width_tag = (signal.bits > 1).then(|| format!("[{}]", signal.bits));
                    let current_override = viewport.radix_overrides.get(&signal.id).copied();
                    let view_for_menu = view.clone();

                    signal_row_elements.push(
                        div()
                            .id(("sim-signal-row", row_idx))
                            .test_support()
                            .h(px(ROW_HEIGHT_PX))
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl(px(indent))
                            .pr_2()
                            .bg(row_bg)
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.shared
                                    .simulation
                                    .borrow_mut()
                                    .viewport
                                    .selected_signal_id = Some(sig_id.clone());
                                cx.notify();
                            }))
                            .context_menu(move |menu, window, _cx| {
                                let sig_id_auto = sig_id_for_menu.clone();
                                let mut menu = menu.item(
                                    PopupMenuItem::new("Radix: Auto")
                                        .checked(current_override.is_none())
                                        .on_click(window.listener_for(
                                            &view_for_menu,
                                            move |this, _, _, cx| {
                                                this.shared
                                                    .simulation
                                                    .borrow_mut()
                                                    .viewport
                                                    .radix_overrides
                                                    .remove(&sig_id_auto);
                                                cx.notify();
                                            },
                                        )),
                                );
                                for &r in ValueRadix::ALL {
                                    let sig_id_r = sig_id_for_menu.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(format!("Radix: {}", r.label()))
                                            .checked(current_override == Some(r))
                                            .on_click(window.listener_for(
                                                &view_for_menu,
                                                move |this, _, _, cx| {
                                                    this.shared
                                                        .simulation
                                                        .borrow_mut()
                                                        .viewport
                                                        .radix_overrides
                                                        .insert(sig_id_r.clone(), r);
                                                    cx.notify();
                                                },
                                            )),
                                    );
                                }
                                menu
                            })
                            .child(if *has_children {
                                let chevron = if *expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                };
                                div()
                                    .id(("sim-signal-expand", row_idx))
                                    .flex_none()
                                    .w(px(14.0))
                                    .h(px(16.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        let mut sim = this.shared.simulation.borrow_mut();
                                        if !sim.viewport.expanded_signals.remove(&sig_id_for_expand)
                                        {
                                            sim.viewport
                                                .expanded_signals
                                                .insert(sig_id_for_expand.clone());
                                        }
                                        drop(sim);
                                        cx.notify();
                                    }))
                                    .child(
                                        Icon::new(chevron)
                                            .size(px(11.0))
                                            .text_color(theme.muted_foreground),
                                    )
                                    .into_any_element()
                            } else {
                                div().flex_none().w(px(14.0)).into_any_element()
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(11.0))
                                    .text_xs()
                                    .text_color(dir_color)
                                    .child(dir_glyph),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(name_color)
                                    .child(signal.name.clone()),
                            )
                            .when_some(width_tag, |this, tag| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_xs()
                                        .text_color(theme.muted_foreground.alpha(0.75))
                                        .child(tag),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .max_w(px(92.0))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_xs()
                                    .text_color(value_color)
                                    .child(live_value),
                            )
                            .into_any_element(),
                    );
                }
            }
        }

        let failure_time_ps = matches!(
            entry.report.status,
            TestStatus::Failed | TestStatus::Errored
        )
        .then_some(entry.report.sim_time_ps);

        let panel_for_change = cx.entity().downgrade();
        let on_change = Rc::new(move |cx: &mut App| {
            let _ = panel_for_change.update(cx, |_, cx| cx.notify());
        });

        let panel_for_scroll = cx.entity().downgrade();
        let on_scroll_y = Rc::new(move |delta_y: f32, cx: &mut App| {
            let _ = panel_for_scroll.update(cx, |this, cx| {
                let max_scroll = (total_content_h - 120.0).max(0.0);
                this.signal_scroll_y = (this.signal_scroll_y + delta_y).clamp(0.0, max_scroll);
                cx.notify();
            });
        });

        let signal_list_pane = div()
            .id("sim-signal-list-pane")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .overflow_hidden()
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(26.0));
                let max_scroll = (total_content_h - 120.0).max(0.0);
                this.signal_scroll_y =
                    (this.signal_scroll_y - f32::from(delta.y)).clamp(0.0, max_scroll);
                cx.notify();
                cx.stop_propagation();
            }))
            .child(
                div()
                    .h(px(RULER_HEIGHT_PX))
                    .flex_none()
                    .flex()
                    .items_center()
                    .px_1p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.muted.alpha(0.35))
                    .child(
                        Input::new(&self.filter_input)
                            .appearance(false)
                            .xsmall()
                            .cleanable(true)
                            .w_full(),
                    ),
            )
            .child(
                div().flex_1().min_h_0().relative().overflow_hidden().child(
                    div()
                        .w_full()
                        .relative()
                        .top(px(-scroll_y))
                        .flex()
                        .flex_col()
                        .children(signal_row_elements),
                ),
            );

        let canvas = WaveformCanvas {
            id: ElementId::Name("sim-waveform-canvas".into()),
            simulation: self.shared.simulation.clone(),
            wave,
            rows,
            scroll_y,
            failure_time_ps,
            interaction: self.canvas_interaction.clone(),
            on_change,
            on_scroll_y,
        };

        let waveform_split = h_resizable("sim-waveform-horizontal")
            .with_state(&self.horizontal_resizable)
            .with_handle_appearance(sash_handle_appearance())
            .child(
                resizable_panel()
                    .size(px(280.0))
                    .size_range(px(180.0)..px(520.0))
                    .child(signal_list_pane),
            )
            .child(resizable_panel().child(div().size_full().overflow_hidden().child(canvas)));

        div()
            .flex()
            .size_full()
            .min_h_0()
            .overflow_hidden()
            .children(self.render_test_list(cx))
            .child(div().flex_1().min_w_0().h_full().child(waveform_split))
            .into_any_element()
    }

    fn synchronize_console(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let theme = cx.theme().clone();
        let palette = (
            theme.danger,
            theme.warning,
            theme.success,
            theme.foreground,
            theme.muted_foreground,
        );

        let (filter, line_wrap, test_key, text, decorations, line_meta) = {
            let sim = self.shared.simulation.borrow();
            let filter = sim.console_filter;
            let line_wrap = sim.console_line_wrap;
            let test_key = Some((sim.run_id, sim.selected_test));
            let mut text = String::new();
            let mut decorations = Vec::new();
            let mut line_meta: Vec<ConsoleLineMeta> = Vec::new();

            if let Some(entry) = sim.selected_entry() {
                for line in &entry.console_lines {
                    if filter == ConsoleFilter::Errors
                        && !matches!(
                            line.severity,
                            ConsoleSeverity::Error | ConsoleSeverity::Warning
                        )
                    {
                        continue;
                    }
                    if !text.is_empty() || !line_meta.is_empty() {
                        text.push('\n');
                    }
                    let start = text.len();
                    text.push_str(&line.text);
                    let end = text.len();
                    let color = if filter == ConsoleFilter::Raw {
                        palette.3
                    } else {
                        match line.severity {
                            ConsoleSeverity::Error => palette.0,
                            ConsoleSeverity::Warning => palette.1,
                            ConsoleSeverity::Pass => palette.2,
                            ConsoleSeverity::Info => palette.3,
                            ConsoleSeverity::Normal => palette.4,
                        }
                    };
                    if start < end {
                        decorations.push(TextDecoration::new(
                            start..end,
                            HighlightStyle {
                                color: Some(color),
                                ..Default::default()
                            },
                        ));
                    }
                    line_meta.push((line.timestamp_ps, line.location.clone()));
                }
            } else {
                for line in &sim.run_log {
                    if !text.is_empty() || !line_meta.is_empty() {
                        text.push('\n');
                    }
                    let start = text.len();
                    text.push_str(line);
                    let end = text.len();
                    if start < end {
                        decorations.push(TextDecoration::new(
                            start..end,
                            HighlightStyle {
                                color: Some(palette.4),
                                ..Default::default()
                            },
                        ));
                    }
                    line_meta.push((None, None));
                }
            }

            if line_meta.is_empty() {
                let placeholder = if filter == ConsoleFilter::Errors {
                    "No warnings or errors in console output."
                } else {
                    "No console output recorded."
                };
                text.push_str(placeholder);
                decorations.push(TextDecoration::new(
                    0..text.len(),
                    HighlightStyle {
                        color: Some(palette.4),
                        ..Default::default()
                    },
                ));
                line_meta.push((None, None));
            }

            (filter, line_wrap, test_key, text, decorations, line_meta)
        };

        if self.console_last_wrap != line_wrap {
            self.console_last_wrap = line_wrap;
            self.console_editor.update(cx, |state, cx| {
                state.set_soft_wrap(line_wrap, window, cx);
                if line_wrap {
                    let current_y = state.scroll_y_f64();
                    state.set_scroll_offset(point(px(0.0), px(current_y as f32)), cx);
                }
            });
            if line_wrap {
                self.console_smooth_scroll.stop();
            }
        }

        let content_changed = text != self.console_last_text
            || self.console_last_test_key != test_key
            || self.console_last_filter != filter;
        if content_changed {
            let same_context =
                self.console_last_test_key == test_key && self.console_last_filter == filter;
            let (prev_scroll, prev_scroll_y) = {
                let state = self.console_editor.read(cx);
                (state.scroll_offset(), state.scroll_y_f64())
            };
            self.console_editor.update(cx, |state, cx| {
                state.set_readonly(false, cx);
                state.set_value(text.clone(), window, cx);
                state.set_readonly(true, cx);
                if same_context {
                    state.set_scroll_offset(prev_scroll, cx);
                    state.set_scroll_y_f64(prev_scroll_y, cx);
                } else {
                    state.set_selected_range(0..0, cx);
                    state.set_scroll_offset(point(px(0.0), px(0.0)), cx);
                    state.set_scroll_y_f64(0.0, cx);
                }
            });
            if !same_context {
                self.console_smooth_scroll.stop();
            }
            self.console_decorations.set(decorations, cx);
            *self.console_line_meta.borrow_mut() = line_meta;
            self.console_last_text = text;
            self.console_last_palette = Some(palette);
            self.console_last_filter = filter;
            self.console_last_test_key = test_key;
        } else if self.console_last_palette != Some(palette) {
            self.console_decorations.set(decorations, cx);
            self.console_last_palette = Some(palette);
        }
    }

    fn render_console_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sim = self.shared.simulation.borrow();
        let filter = sim.console_filter;
        let selected_entry = sim.selected_entry().cloned();
        drop(sim);

        let header_title = selected_entry
            .as_ref()
            .map(|entry| {
                format!(
                    "Console Output — {} · {} ({}, {} ms)",
                    entry.file_name(),
                    entry.report.name,
                    format_time_ps(entry.report.sim_time_ps),
                    entry.report.wall_ms
                )
            })
            .unwrap_or_else(|| "Console Output".to_owned());

        let filter_chip = |id: &'static str, target: ConsoleFilter| {
            let active = filter == target;
            Button::new(id)
                .custom(
                    ButtonCustomVariant::new(cx)
                        .color(if active {
                            theme.primary.alpha(0.22)
                        } else {
                            theme.muted.alpha(0.4)
                        })
                        .foreground(if active {
                            theme.foreground
                        } else {
                            theme.muted_foreground
                        })
                        .hover(theme.muted)
                        .hover_foreground(theme.foreground)
                        .active(theme.primary.alpha(0.30)),
                )
                .xsmall()
                .label(target.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.shared.simulation.borrow_mut().console_filter = target;
                    cx.notify();
                }))
        };

        let header = div()
            .h(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .px_2p5()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(header_title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(filter_chip("sim-console-all", ConsoleFilter::All))
                    .child(filter_chip("sim-console-errors", ConsoleFilter::Errors))
                    .child(filter_chip("sim-console-raw", ConsoleFilter::Raw))
                    .child(
                        Button::new("sim-console-collapse")
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .color(transparent_black())
                                    .foreground(theme.muted_foreground)
                                    .hover(theme.muted)
                                    .hover_foreground(theme.foreground)
                                    .active(theme.border),
                            )
                            .xsmall()
                            .label(if self.console_collapsed { "▲" } else { "▼" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.console_collapsed = !this.console_collapsed;
                                cx.notify();
                            })),
                    ),
            );

        if self.console_collapsed {
            return div()
                .id("sim-console-section")
                .test_support()
                .w_full()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(theme.border)
                .child(header)
                .into_any_element();
        }

        let failure_banner = selected_entry.as_ref().and_then(|entry| {
            let msg = entry.report.message.as_ref()?;
            let is_err = matches!(
                entry.report.status,
                TestStatus::Failed | TestStatus::Errored
            );
            if !is_err {
                return None;
            }
            let location = entry.report.location.clone();
            let fail_time = (entry.report.sim_time_ps > 0).then_some(entry.report.sim_time_ps);
            Some(
                div()
                    .id("sim-failure-banner")
                    .test_support()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .bg(theme.danger.alpha(0.14))
                    .border_b_1()
                    .border_color(theme.danger.alpha(0.35))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme.mono_font_family.clone())
                            .text_xs()
                            .text_color(theme.danger)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(msg.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .when_some(fail_time, |this, t_ps| {
                                this.child(
                                    Button::new("sim-jump-failure-time")
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .color(theme.danger.alpha(0.22))
                                                .foreground(theme.foreground)
                                                .hover(theme.danger.alpha(0.35))
                                                .hover_foreground(theme.foreground)
                                                .active(theme.danger.alpha(0.45)),
                                        )
                                        .xsmall()
                                        .label(format!("@ {}", format_time_ps(t_ps)))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.shared
                                                .simulation
                                                .borrow_mut()
                                                .viewport
                                                .jump_to_time(t_ps);
                                            cx.notify();
                                        })),
                                )
                            })
                            .when_some(location, |this, (path, line)| {
                                let file_label = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("test")
                                    .to_owned();
                                this.child(
                                    Button::new("sim-jump-failure-loc")
                                        .custom(
                                            ButtonCustomVariant::new(cx)
                                                .color(theme.muted.alpha(0.6))
                                                .foreground(theme.foreground)
                                                .hover(theme.muted)
                                                .hover_foreground(theme.foreground)
                                                .active(theme.border),
                                        )
                                        .xsmall()
                                        .label(format!("{file_label}:{line}"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.open_source_location(
                                                path.clone(),
                                                line,
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                            }),
                    ),
            )
        });

        let menu_editor = self.console_editor.downgrade();
        let line_meta = self.console_line_meta.clone();
        let shared_for_menu = self.shared.clone();
        let editor_view = SmoothScrollEditor::new(
            "smooth-scroll-sim-console",
            &self.console_smooth_scroll,
            Editor::new(&self.console_editor)
                .aria_label("Simulation Console Output")
                .size_full()
                .bordered(false)
                .rounded_none()
                .readonly(true)
                .context_menu(move |menu, _, cx| {
                    let (mut menu, cursor_line) = match menu_editor.upgrade() {
                        Some(editor) => {
                            let state = editor.read(cx);
                            let line = state.cursor_position().line as usize;
                            let menu =
                                default_context_menu(menu, state.context_menu_capabilities());
                            (menu, Some(line))
                        }
                        None => (menu, None),
                    };
                    if let Some(line) = cursor_line
                        && let Some((ts, loc)) = line_meta.borrow().get(line)
                        && (ts.is_some() || loc.is_some())
                    {
                        menu = menu.separator();
                        if let Some(ts) = ts {
                            menu = menu.menu(
                                format!("Jump to {}", format_time_ps(*ts)),
                                Box::new(SimJumpConsoleTimestamp),
                            );
                        }
                        if let Some((path, line_num)) = loc {
                            let file_label =
                                path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                            menu = menu.menu(
                                format!("Open {file_label}:{line_num}"),
                                Box::new(SimOpenConsoleLocation),
                            );
                        }
                    }
                    let wrap = shared_for_menu.simulation.borrow().console_line_wrap;
                    menu.separator().menu_with_check(
                        "Wrap Lines",
                        wrap,
                        Box::new(SimToggleConsoleLineWrap),
                    )
                }),
        );

        let console_body = div()
            .id("sim-console-body")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .font_family(theme.mono_font_family.clone())
            .text_xs()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _, cx| {
                    if event.click_count != 1 || event.modifiers.shift {
                        return;
                    }
                    let (empty_selection, line) = {
                        let state = this.console_editor.read(cx);
                        (
                            state.selected_range().is_empty(),
                            state.cursor_position().line as usize,
                        )
                    };
                    if !empty_selection {
                        return;
                    }
                    if let Some((Some(ts), _)) = this.console_line_meta.borrow().get(line) {
                        this.shared
                            .simulation
                            .borrow_mut()
                            .viewport
                            .jump_to_time(*ts);
                        cx.notify();
                    }
                }),
            )
            .child(editor_view);

        div()
            .id("sim-console-section")
            .test_support()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme.background)
            .child(header)
            .children(failure_banner)
            .child(console_body)
            .into_any_element()
    }
}

impl Render for SimulationPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_selected_waveform_loading(cx);
        self.synchronize_console(window, cx);
        let theme = cx.theme().clone();

        let body = if self.console_collapsed {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_waveform_section(cx)),
                )
                .child(self.render_console_section(cx))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .child(
                    v_resizable("sim-panel-vertical")
                        .with_state(&self.vertical_resizable)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(resizable_panel().child(self.render_waveform_section(cx)))
                        .child(
                            resizable_panel()
                                .size(px(190.0))
                                .size_range(px(80.0)..px(500.0))
                                .child(self.render_console_section(cx)),
                        ),
                )
                .into_any_element()
        };

        div()
            .id("simulation-panel")
            .test_support()
            .key_context(SIMULATION_PANEL_CONTEXT)
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .text_color(theme.foreground)
            .on_action(cx.listener(|this, _: &SimZoomIn, _, cx| {
                this.shared
                    .simulation
                    .borrow_mut()
                    .viewport
                    .zoom_around(0.5, 0.68);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SimZoomOut, _, cx| {
                this.shared
                    .simulation
                    .borrow_mut()
                    .viewport
                    .zoom_around(0.5, 1.45);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SimFitWaveform, _, cx| {
                this.shared
                    .simulation
                    .borrow_mut()
                    .viewport
                    .fit_to_duration();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SimPrevEdge, _, cx| {
                this.jump_edge(false, cx);
            }))
            .on_action(cx.listener(|this, _: &SimNextEdge, _, cx| {
                this.jump_edge(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SimToggleConsoleLineWrap, _, cx| {
                let mut sim = this.shared.simulation.borrow_mut();
                sim.console_line_wrap = !sim.console_line_wrap;
                drop(sim);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SimJumpConsoleTimestamp, _, cx| {
                let line = this.console_editor.read(cx).cursor_position().line as usize;
                if let Some((Some(ts), _)) = this.console_line_meta.borrow().get(line) {
                    this.shared
                        .simulation
                        .borrow_mut()
                        .viewport
                        .jump_to_time(*ts);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &SimOpenConsoleLocation, window, cx| {
                let line = this.console_editor.read(cx).cursor_position().line as usize;
                let loc = this
                    .console_line_meta
                    .borrow()
                    .get(line)
                    .and_then(|(_, loc)| loc.clone());
                if let Some((path, line_num)) = loc {
                    this.open_source_location(path, line_num, window, cx);
                }
            }))
            .child(self.render_header(cx))
            .child(body)
    }
}

/// Resolves a workspace file path (even if canonicalized or relative) to a `FileId` if open in the workspace.
pub(crate) fn find_document_by_path(
    shared: &SharedWorkspace,
    path: &Path,
) -> Option<alchitry_diagnostics::FileId> {
    let target_canon = fs::canonicalize(path).ok();
    let docs = shared.documents.borrow();
    for doc in docs.iter() {
        if doc.path == path {
            return Some(doc.id);
        }
        if let Some(canon) = &target_canon
            && fs::canonicalize(&doc.path).ok().as_ref() == Some(canon)
        {
            return Some(doc.id);
        }
    }
    if path.is_relative() {
        let mut suffix_matches = docs.iter().filter(|doc| doc.path.ends_with(path));
        if let Some(first) = suffix_matches.next()
            && suffix_matches.next().is_none()
        {
            return Some(first.id);
        }
    }
    None
}
