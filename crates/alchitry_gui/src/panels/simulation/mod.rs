pub(crate) mod analysis;
pub(crate) mod canvas;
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
    LoadedWaveform, ScopeStyle, SignalRole, ValueRadix, WaveSignal, WaveformLoadOptions,
    format_time_ps, load_waveform, parse_value_query,
};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{
            Editor, EditorState, InputEvent, InputState, TextDecoration, TextDecorationCollection,
            default_context_menu,
        },
        menu::{ContextMenuExt, PopupMenuItem},
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    services::jobs::SimulationJobConfig,
    ui::{
        BoundsObserver, DragSessionListener, LabsDropdownMenu, MultiSliderOption, PanelToolbar,
        ReorderBoundsRegistry, SmoothEditorScroll, SmoothScrollEditor, SmoothScrollExt,
        SmoothScrollHandle, danger_button,
        drag_reorder::{DRAG_ALPHA, pick_drop_slot},
        dropdown_button, fading_tab_close_button, icon_button, multi_slider, multi_slider_compact,
        primary_button, sash_handle_appearance, secondary_button, secondary_icon_button,
        subtle_danger_button, tab_close_button, text_input, toggle_button,
    },
    workspace::{SharedWorkspace, WorkspaceShell},
};

use analysis::{OwnedWaveformSnapshot, ProjectWaveformIndex, SignalSourceLocation};
use canvas::{CanvasInteractionState, ROW_HEIGHT_PX, RULER_HEIGHT_PX, WaveformCanvas};
pub(crate) use state::{
    ConsoleFilter, ConsoleSeverity, ExpandedBitsCache, SignalScopeFilter, SimulationModel,
    SimulationRunState, VisibleRow, VisibleRowsCache, WaveformLoadState,
    extract_python_test_functions, find_signal_with_kind,
};
#[cfg(test)]
pub(crate) use state::{find_signal_by_id, flatten_visible_rows};

pub(crate) const SIMULATION_PANEL_CONTEXT: &str = "SimulationPanel";

actions!(
    alchitry_simulation_panel,
    [
        SimZoomIn,
        SimZoomOut,
        SimFitWaveform,
        SimPrevEdge,
        SimNextEdge,
        SimValueSearchPrev,
        SimValueSearchNext,
        SimToggleConsoleLineWrap,
        SimJumpConsoleTimestamp,
        SimOpenConsoleLocation
    ]
);

type ConsoleLineMeta = (Option<u64>, Option<(PathBuf, u32)>);

#[derive(Clone, Debug)]
struct PinnedDragState {
    from_index: usize,
    signal_name: String,
    current_y: f32,
    grab_offset_y: f32,
    active_slot: Option<usize>,
}

struct ValueSearchCacheEntry {
    wave: std::sync::Weak<LoadedWaveform>,
    transitions: alchitry_waveform::TransitionsId,
    transitions_len: usize,
    selected_signal_id: Option<String>,
    waveform_index: std::sync::Weak<analysis::ProjectWaveformIndex>,
    target_module: Option<String>,
    query_text: String,
    enum_table: Option<std::sync::Weak<alchitry_waveform::EnumStateTable>>,
    matches: Vec<u64>,
}

#[derive(Clone, Debug)]
enum PendingLazyJump {
    ValueMatch {
        wave: std::sync::Weak<LoadedWaveform>,
        signal_id: String,
        query_text: String,
        forward: bool,
    },
    Edge {
        wave: std::sync::Weak<LoadedWaveform>,
        signal_id: String,
        forward: bool,
    },
}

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
    pub(crate) value_search_input: Entity<InputState>,
    _value_search_subscription: Subscription,
    pin_drag: Option<PinnedDragState>,
    pin_bounds: ReorderBoundsRegistry<usize>,
    canvas_interaction: Rc<RefCell<CanvasInteractionState>>,
    bit_children_cache: RefCell<ExpandedBitsCache>,
    visible_rows_cache: RefCell<VisibleRowsCache>,
    value_search_cache: RefCell<Option<ValueSearchCacheEntry>>,
    pending_lazy_jump: Option<PendingLazyJump>,
    signal_scroll_y: f32,
    signal_max_scroll_y: Cell<f32>,
    pub(crate) console_editor: Entity<EditorState>,
    console_smooth_scroll: SmoothEditorScroll,
    console_decorations: TextDecorationCollection,
    console_line_meta: Rc<RefCell<Vec<ConsoleLineMeta>>>,
    console_last_text: String,
    console_last_palette: Option<(Hsla, Hsla, Hsla, Hsla, Hsla)>,
    console_last_filter: ConsoleFilter,
    console_last_wrap: bool,
    console_last_test_key: Option<(u64, Option<usize>)>,
    console_last_source_sig: Option<(usize, usize)>,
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
                    this.canvas_interaction.borrow_mut().stop_momentum();
                    this.signal_scroll_y = 0.0;
                    cx.notify();
                }
            },
        );
        let value_search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Find value…"));
        let value_search_subscription = cx.subscribe_in(
            &value_search_input,
            window,
            |this, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    this.shared
                        .simulation
                        .borrow_mut()
                        .viewport
                        .value_search_query = text;
                    if matches!(
                        this.pending_lazy_jump,
                        Some(PendingLazyJump::ValueMatch { .. })
                    ) {
                        this.pending_lazy_jump = None;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { shift, .. } => {
                    this.jump_value_match(!*shift, cx);
                }
                InputEvent::Focus | InputEvent::Blur => {}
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
            value_search_input,
            _value_search_subscription: value_search_subscription,
            pin_drag: None,
            pin_bounds: ReorderBoundsRegistry::default(),
            canvas_interaction: Rc::new(RefCell::new(CanvasInteractionState::default())),
            bit_children_cache: RefCell::new(ExpandedBitsCache::default()),
            visible_rows_cache: RefCell::new(VisibleRowsCache::default()),
            value_search_cache: RefCell::new(None),
            pending_lazy_jump: None,
            signal_scroll_y: 0.0,
            signal_max_scroll_y: Cell::new(0.0),
            console_editor,
            console_smooth_scroll,
            console_decorations,
            console_line_meta: Rc::new(RefCell::new(Vec::new())),
            console_last_text: String::new(),
            console_last_palette: None,
            console_last_filter: ConsoleFilter::All,
            console_last_wrap: initial_wrap,
            console_last_test_key: None,
            console_last_source_sig: None,
            test_list_scroll: SmoothScrollHandle::default(),
            show_test_list: None,
            console_collapsed: false,
            loading_keys: Rc::new(RefCell::new(Vec::new())),
        };
        panel.ensure_waveform_index_fresh(cx);
        panel.ensure_selected_waveform_loading(cx);
        panel
    }

    fn project_root(&self) -> Option<PathBuf> {
        self.shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.path.parent().map(Path::to_path_buf))
    }

    fn sv_waveform_config(&self) -> (Vec<(String, String)>, Vec<PathBuf>) {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let defines = session.info.sv_defines.clone();
        let mut include_dirs = session.info.sv_include_dirs.clone();
        if let Some(root) = session.info.path.parent() {
            let source_dir = root.join(alchitry_project::SOURCE_DIR);
            if !include_dirs.contains(&source_dir) {
                include_dirs.push(source_dir);
            }
        }
        (defines, include_dirs)
    }

    fn ensure_waveform_index_fresh(&self, cx: &mut Context<Self>) {
        let (sv_defines, sv_include_dirs) = self.sv_waveform_config();
        let docs = self.shared.documents.borrow();
        let mut count = 0usize;
        let mut sig_hash = 0u64;
        let mix_bytes = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h = h.wrapping_mul(1_099_511_628_211).wrapping_add(u64::from(b));
            }
            *h = h.wrapping_mul(1_099_511_628_211).wrapping_add(0xff);
        };
        for doc in docs.iter() {
            count += 1;
            sig_hash = sig_hash
                .wrapping_mul(1_099_511_628_211)
                .wrapping_add(u64::from(doc.id.0))
                .wrapping_add(doc.revision.wrapping_mul(31))
                .wrapping_add(doc.text.len() as u64);
        }
        for (k, v) in &sv_defines {
            mix_bytes(&mut sig_hash, k.as_bytes());
            mix_bytes(&mut sig_hash, v.as_bytes());
        }
        for dir in &sv_include_dirs {
            mix_bytes(&mut sig_hash, dir.to_string_lossy().as_bytes());
        }
        let signature = (count, sig_hash);
        let mut sim = self.shared.simulation.borrow_mut();
        let target_module = sim
            .selected_entry()
            .and_then(|entry| entry.report.target_module.clone());
        if sim.viewport.target_module != target_module {
            sim.viewport.target_module = target_module;
        }
        if sim.waveform_index_sig == Some(signature)
            || sim.waveform_index_inflight_sig == Some(signature)
        {
            return;
        }

        let snapshot =
            OwnedWaveformSnapshot::from_document_store(&docs, sv_defines, sv_include_dirs);
        drop(docs);

        #[cfg(test)]
        {
            let _ = cx;
            let built = Arc::new(ProjectWaveformIndex::from_snapshot(&snapshot));
            sim.viewport.waveform_index = built;
            sim.waveform_index_sig = Some(signature);
            sim.waveform_index_inflight_sig = None;
            self.visible_rows_cache.borrow_mut().invalidate();
            *self.value_search_cache.borrow_mut() = None;
        }

        #[cfg(not(test))]
        {
            struct InflightResetGuard {
                sim: Rc<RefCell<SimulationModel>>,
                signature: (usize, u64),
                armed: bool,
            }

            impl InflightResetGuard {
                fn disarm(mut self) {
                    self.armed = false;
                }
            }

            impl Drop for InflightResetGuard {
                fn drop(&mut self) {
                    if self.armed
                        && let Ok(mut sim) = self.sim.try_borrow_mut()
                        && sim.waveform_index_inflight_sig == Some(self.signature)
                    {
                        sim.waveform_index_inflight_sig = None;
                    }
                }
            }

            sim.waveform_index_inflight_sig = Some(signature);
            drop(sim);

            let shared_sim = self.shared.simulation.clone();
            let guard = InflightResetGuard {
                sim: shared_sim.clone(),
                signature,
                armed: true,
            };
            let panel = cx.entity().downgrade();
            cx.spawn(async move |_, cx| {
                let built = cx
                    .background_executor()
                    .spawn(async move { Arc::new(ProjectWaveformIndex::from_snapshot(&snapshot)) })
                    .await;
                let mut updated = false;
                {
                    let mut sim = shared_sim.borrow_mut();
                    if sim.waveform_index_inflight_sig == Some(signature) {
                        sim.viewport.waveform_index = built;
                        sim.waveform_index_sig = Some(signature);
                        sim.waveform_index_inflight_sig = None;
                        updated = true;
                    }
                }
                guard.disarm();
                if updated {
                    let _ = panel.update(cx, |this, cx| {
                        this.visible_rows_cache.borrow_mut().invalidate();
                        *this.value_search_cache.borrow_mut() = None;
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn persist_layout(&self) {
        let project_root = self.project_root();
        self.shared
            .simulation
            .borrow_mut()
            .persist_selected_layout(project_root.as_deref());
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = self.tab_group.as_ref().and_then(WeakEntity::upgrade) {
            group.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn on_simulation_updated(&mut self, cx: &mut Context<Self>) {
        self.ensure_waveform_index_fresh(cx);
        self.ensure_selected_waveform_loading(cx);
        self.notify_tab_group(cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn signal_scroll_y(&self) -> f32 {
        self.signal_scroll_y
    }

    pub(crate) fn select_test(&mut self, index: usize, cx: &mut Context<Self>) {
        self.ensure_waveform_index_fresh(cx);
        let project_root = self.project_root();
        {
            let mut sim = self.shared.simulation.borrow_mut();
            if index >= sim.tests.len() {
                return;
            }
            sim.selected_test = Some(index);
            let entry = sim.tests[index].clone();
            let failure_ps = matches!(
                entry.report.status,
                TestStatus::Failed | TestStatus::Errored
            )
            .then_some(entry.report.sim_time_ps);
            let saved = sim.saved_layout_for_entry(&entry, project_root.as_deref());
            if let WaveformLoadState::Loaded(wave) = entry.waveform {
                sim.viewport.sync_for_waveform_with_layout(
                    &wave,
                    failure_ps,
                    entry.report.target_module,
                    saved.as_ref(),
                );
            }
        }
        self.pin_drag = None;
        self.canvas_interaction.borrow_mut().stop_momentum();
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
            let wave = load_waveform(
                &wave_path,
                &WaveformLoadOptions {
                    style,
                    target_module: target_module.as_deref(),
                    ports: &ports,
                    name_map: name_map.as_ref(),
                    sim_time_ps_hint: sim_time_ps,
                },
            )?;
            Ok((Arc::new(wave), name_map.map(Arc::new)))
        };

        #[cfg(test)]
        {
            let result = load_fn();
            self.loading_keys.borrow_mut().retain(|k| k != &key);
            self.apply_waveform_result(run_id, &key, result, cx);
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
                    this.apply_waveform_result(run_id, &key, result, cx);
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
        result: Result<(Arc<LoadedWaveform>, Option<Arc<NameMap>>), String>,
        cx: &mut Context<Self>,
    ) {
        self.ensure_waveform_index_fresh(cx);
        let project_root = self.project_root();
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
                Ok((wave, name_map)) => {
                    sim.tests[pos].waveform = WaveformLoadState::Loaded(wave.clone());
                    sim.tests[pos].name_map = name_map;
                    if is_selected {
                        let entry = sim.tests[pos].clone();
                        let saved = sim.saved_layout_for_entry(&entry, project_root.as_deref());
                        sim.viewport.sync_for_waveform_with_layout(
                            &wave,
                            failure_ps,
                            entry.report.target_module,
                            saved.as_ref(),
                        );
                    }
                }
                Err(error) => {
                    sim.tests[pos].waveform = WaveformLoadState::Failed(error);
                }
            }
        }
    }

    pub(crate) fn toggle_pin_signal(&mut self, signal_id: &str, cx: &mut Context<Self>) {
        self.shared
            .simulation
            .borrow_mut()
            .viewport
            .toggle_pin(signal_id);
        self.persist_layout();
        cx.notify();
    }

    pub(crate) fn move_pinned_signal_up(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .move_pinned_up(idx)
        {
            self.persist_layout();
            cx.notify();
        }
    }

    pub(crate) fn move_pinned_signal_down(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .move_pinned_down(idx)
        {
            self.persist_layout();
            cx.notify();
        }
    }

    pub(crate) fn reorder_pinned_signal(
        &mut self,
        from_idx: usize,
        slot: usize,
        cx: &mut Context<Self>,
    ) {
        if self
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .reorder_pinned_to_slot(from_idx, slot)
        {
            self.persist_layout();
            cx.notify();
        }
    }

    fn resolve_target_signal(
        &self,
        wave: &Arc<LoadedWaveform>,
        viewport: &state::WaveformViewport,
    ) -> Option<(Arc<WaveSignal>, bool)> {
        if let Some(id) = viewport.selected_signal_id.as_deref()
            && let Some(found) = find_signal_with_kind(wave, id)
        {
            return Some(found);
        }
        let rows = self.visible_rows_cache.borrow_mut().get_or_build(
            wave,
            viewport,
            &mut self.bit_children_cache.borrow_mut(),
        );
        rows.iter()
            .find_map(|row| match row {
                VisibleRow::Signal {
                    signal,
                    is_bit_slice,
                    ..
                } if !signal.is_clock_without_loading() => Some((signal.clone(), *is_bit_slice)),
                _ => None,
            })
            .or_else(|| {
                rows.iter().find_map(|row| match row {
                    VisibleRow::Signal {
                        signal,
                        is_bit_slice,
                        ..
                    } => Some((signal.clone(), *is_bit_slice)),
                    _ => None,
                })
            })
    }

    fn spawn_lazy_preload_batch(
        &self,
        batch: Vec<alchitry_waveform::WaveTransitions>,
        cx: &mut Context<Self>,
    ) {
        if batch.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move { alchitry_waveform::WaveTransitions::preload_many(&batch) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                panel.finish_lazy_preload(loaded > 0, cx);
            });
        })
        .detach();
    }

    fn finish_lazy_preload(&mut self, any_loaded: bool, cx: &mut Context<Self>) {
        if any_loaded {
            self.visible_rows_cache.borrow_mut().invalidate();
            *self.value_search_cache.borrow_mut() = None;
        }

        let mut jumped = false;
        if let Some(pending) = self.pending_lazy_jump.clone() {
            let live_query = self.value_search_input.read(cx).value().trim().to_owned();
            let mut sim = self.shared.simulation.borrow_mut();
            let Some(wave) = sim.selected_waveform().cloned() else {
                self.pending_lazy_jump = None;
                drop(sim);
                if any_loaded {
                    cx.notify();
                }
                return;
            };
            let (pending_wave, signal_id) = match &pending {
                PendingLazyJump::ValueMatch {
                    wave, signal_id, ..
                }
                | PendingLazyJump::Edge {
                    wave, signal_id, ..
                } => (wave, signal_id.as_str()),
            };
            let same_wave = pending_wave
                .upgrade()
                .is_some_and(|expected| Arc::ptr_eq(&expected, &wave));
            let still_valid = same_wave
                && match &pending {
                    PendingLazyJump::ValueMatch {
                        signal_id,
                        query_text,
                        ..
                    } => {
                        sim.viewport.selected_signal_id.as_deref() == Some(signal_id.as_str())
                            && live_query == *query_text
                    }
                    PendingLazyJump::Edge { signal_id, .. } => {
                        match sim.viewport.selected_signal_id.as_deref() {
                            Some(id) => id == signal_id.as_str(),
                            None => self
                                .resolve_target_signal(&wave, &sim.viewport)
                                .is_some_and(|(resolved, _)| resolved.id == *signal_id),
                        }
                    }
                };

            if !still_valid {
                self.pending_lazy_jump = None;
            } else if let Some((signal, is_bit_slice)) = find_signal_with_kind(&wave, signal_id) {
                if signal.is_loaded() {
                    self.pending_lazy_jump = None;
                    jumped = match pending {
                        PendingLazyJump::ValueMatch {
                            query_text,
                            forward,
                            ..
                        } => Self::execute_loaded_value_match_jump(
                            &mut sim.viewport,
                            &signal,
                            is_bit_slice,
                            &query_text,
                            forward,
                        ),
                        PendingLazyJump::Edge { forward, .. } => {
                            Self::execute_loaded_edge_jump(&mut sim.viewport, &signal, forward)
                        }
                    };
                } else if !signal.transitions.is_loading() {
                    self.pending_lazy_jump = None;
                }
            } else {
                self.pending_lazy_jump = None;
            }
        }

        if jumped {
            self.canvas_interaction.borrow_mut().stop_momentum();
        }

        if any_loaded || jumped {
            cx.notify();
        }
    }

    fn execute_loaded_value_match_jump(
        viewport: &mut state::WaveformViewport,
        signal: &WaveSignal,
        is_bit_slice: bool,
        query_text: &str,
        forward: bool,
    ) -> bool {
        let enum_table = (!is_bit_slice)
            .then(|| viewport.enum_table_for(signal))
            .flatten();
        let Some(query) = parse_value_query(query_text, enum_table.as_deref()) else {
            return false;
        };
        let now = viewport.cursor_ps.unwrap_or(0);
        let matches = signal.matching_transitions(&query);
        if matches.is_empty() {
            return false;
        }
        let target_ps = if forward {
            signal
                .next_value_match(now, &query)
                .or_else(|| matches.first().copied())
        } else {
            signal
                .prev_value_match(now, &query)
                .or_else(|| matches.last().copied())
        };
        if let Some(target_ps) = target_ps {
            viewport.jump_to_time(target_ps);
            return true;
        }
        false
    }

    fn execute_loaded_edge_jump(
        viewport: &mut state::WaveformViewport,
        signal: &WaveSignal,
        forward: bool,
    ) -> bool {
        let now = viewport.cursor_ps.unwrap_or(0);
        let next_ps = if forward {
            signal.next_edge(now)
        } else {
            signal.prev_edge(now)
        };
        if let Some(target_ps) = next_ps {
            viewport.jump_to_time(target_ps);
            return true;
        }
        false
    }

    fn schedule_visible_lazy_loads(
        &self,
        wave: &Arc<LoadedWaveform>,
        rows: &[VisibleRow],
        first_visible: usize,
        last_visible: usize,
        selected_signal_id: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let preload_end = last_visible.saturating_add(16).min(rows.len());
        let mut batch = Vec::new();
        for row in &rows[first_visible..preload_end] {
            if let VisibleRow::Signal { signal, .. } = row
                && !signal.is_loaded()
                && signal.transitions.try_claim_background_load()
            {
                batch.push(signal.transitions.clone());
            }
        }
        if let Some(selected_id) = selected_signal_id {
            let mut found_in_rows = false;
            for row in rows {
                if let VisibleRow::Signal { signal, .. } = row
                    && signal.id == selected_id
                {
                    found_in_rows = true;
                    if !signal.is_loaded() && signal.transitions.try_claim_background_load() {
                        batch.push(signal.transitions.clone());
                    }
                    break;
                }
            }
            if !found_in_rows
                && let Some((signal, _)) = find_signal_with_kind(wave, selected_id)
                && !signal.is_loaded()
                && signal.transitions.try_claim_background_load()
            {
                batch.push(signal.transitions.clone());
            }
        }
        self.spawn_lazy_preload_batch(batch, cx);
    }

    fn value_search_status(&self, cx: &App) -> Option<(usize, Option<usize>)> {
        let sim = self.shared.simulation.borrow();
        let input_text = self.value_search_input.read(cx).value();
        let query_text = input_text.trim();
        if query_text.is_empty() {
            return None;
        }
        let wave = sim.selected_waveform()?;
        let cursor_ps = sim.viewport.cursor_ps;

        // Fast path: reuse cached match timestamps when waveform, explicit selected signal,
        // waveform index, target module, and query match.
        if sim.viewport.selected_signal_id.is_some() {
            let cache = self.value_search_cache.borrow();
            if let Some(entry) = cache.as_ref()
                && entry.query_text == query_text
                && entry.selected_signal_id == sim.viewport.selected_signal_id
                && entry.target_module == sim.viewport.target_module
                && entry
                    .waveform_index
                    .upgrade()
                    .is_some_and(|idx| Arc::ptr_eq(&idx, &sim.viewport.waveform_index))
                && entry.wave.upgrade().is_some_and(|w| Arc::ptr_eq(&w, wave))
                && entry.transitions.strong_count() > 0
            {
                let current_1_based = cursor_ps
                    .and_then(|cursor| entry.matches.binary_search(&cursor).ok().map(|i| i + 1));
                return Some((entry.matches.len(), current_1_based));
            }
        }

        let (signal, is_bit_slice) = self.resolve_target_signal(wave, &sim.viewport)?;
        if !signal.is_loaded() {
            return None;
        }
        let enum_table = (!is_bit_slice)
            .then(|| sim.viewport.enum_table_for(&signal))
            .flatten();

        {
            let cache = self.value_search_cache.borrow();
            if let Some(entry) = cache.as_ref()
                && entry.query_text == query_text
                && entry.target_module == sim.viewport.target_module
                && match (&entry.enum_table, &enum_table) {
                    (None, None) => true,
                    (Some(weak), Some(cur)) => weak
                        .upgrade()
                        .is_some_and(|cached| Arc::ptr_eq(&cached, cur)),
                    _ => false,
                }
                && entry.transitions_len == signal.transitions.raw_view().len()
                && entry.transitions.matches(&signal.transitions)
            {
                let current_1_based = cursor_ps
                    .and_then(|cursor| entry.matches.binary_search(&cursor).ok().map(|i| i + 1));
                return Some((entry.matches.len(), current_1_based));
            }
        }

        let query = parse_value_query(query_text, enum_table.as_deref())?;
        let matches = signal.matching_transitions(&query);
        let total = matches.len();
        let current_1_based =
            cursor_ps.and_then(|cursor| matches.binary_search(&cursor).ok().map(|idx| idx + 1));
        *self.value_search_cache.borrow_mut() = Some(ValueSearchCacheEntry {
            wave: Arc::downgrade(wave),
            transitions: signal.transitions.identity_id(),
            transitions_len: signal.transitions.raw_view().len(),
            selected_signal_id: sim.viewport.selected_signal_id.clone(),
            waveform_index: Arc::downgrade(&sim.viewport.waveform_index),
            target_module: sim.viewport.target_module.clone(),
            query_text: query_text.to_owned(),
            enum_table: enum_table.as_ref().map(Arc::downgrade),
            matches,
        });
        Some((total, current_1_based))
    }

    pub(crate) fn jump_value_match(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        self.ensure_waveform_index_fresh(cx);
        let live_input = self.value_search_input.read(cx).value().to_string();
        let mut sim = self.shared.simulation.borrow_mut();
        sim.viewport.value_search_query = live_input;
        let query_text = sim.viewport.value_search_query.trim().to_owned();
        if query_text.is_empty() {
            self.pending_lazy_jump = None;
            return false;
        }
        let Some(wave) = sim.selected_waveform().cloned() else {
            self.pending_lazy_jump = None;
            return false;
        };
        let Some((signal, is_bit_slice)) = self.resolve_target_signal(&wave, &sim.viewport) else {
            self.pending_lazy_jump = None;
            return false;
        };
        if sim.viewport.selected_signal_id.is_none() {
            sim.viewport.selected_signal_id = Some(signal.id.clone());
        }
        let enum_table = (!is_bit_slice)
            .then(|| sim.viewport.enum_table_for(&signal))
            .flatten();
        if parse_value_query(&query_text, enum_table.as_deref()).is_none() {
            self.pending_lazy_jump = None;
            return false;
        }
        if !signal.is_loaded() {
            let claimed = signal.transitions.try_claim_background_load();
            if claimed || !signal.is_loaded() {
                self.pending_lazy_jump = Some(PendingLazyJump::ValueMatch {
                    wave: Arc::downgrade(&wave),
                    signal_id: signal.id.clone(),
                    query_text,
                    forward,
                });
                drop(sim);
                if claimed {
                    self.spawn_lazy_preload_batch(vec![signal.transitions.clone()], cx);
                }
                cx.notify();
                return false;
            }
        }
        self.pending_lazy_jump = None;
        if Self::execute_loaded_value_match_jump(
            &mut sim.viewport,
            &signal,
            is_bit_slice,
            &query_text,
            forward,
        ) {
            self.canvas_interaction.borrow_mut().stop_momentum();
            drop(sim);
            cx.notify();
            return true;
        }
        false
    }

    pub(crate) fn resolve_signal_source(
        &self,
        signal: &WaveSignal,
    ) -> Option<SignalSourceLocation> {
        let sim = self.shared.simulation.borrow();
        let entry = sim.selected_entry();
        let target_module = entry.and_then(|e| e.report.target_module.as_deref());
        let name_map = entry.and_then(|e| e.name_map.as_deref());
        let docs = self.shared.documents.borrow();
        sim.viewport
            .waveform_index
            .resolve_signal_source(signal, target_module, name_map, &docs)
    }

    pub(crate) fn jump_to_signal_source(
        &self,
        signal: &WaveSignal,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let Some(location) = self.resolve_signal_source(signal) else {
            return false;
        };
        if let Some(file_id) = location.file_id {
            let offset = location.offset;
            self.defer_shell(window, cx, move |shell, window, cx| {
                shell.open_file_at_offset(file_id, offset, window, cx);
            });
        } else {
            self.open_source_location(location.path, location.line_1_based, window, cx);
        }
        true
    }

    fn jump_edge(&mut self, forward: bool, cx: &mut Context<Self>) {
        let mut sim = self.shared.simulation.borrow_mut();
        let Some(wave) = sim.selected_waveform().cloned() else {
            self.pending_lazy_jump = None;
            return;
        };
        let Some((signal, _)) = self.resolve_target_signal(&wave, &sim.viewport) else {
            self.pending_lazy_jump = None;
            return;
        };
        if !signal.is_loaded() {
            let claimed = signal.transitions.try_claim_background_load();
            if claimed || !signal.is_loaded() {
                self.pending_lazy_jump = Some(PendingLazyJump::Edge {
                    wave: Arc::downgrade(&wave),
                    signal_id: signal.id.clone(),
                    forward,
                });
                drop(sim);
                if claimed {
                    self.spawn_lazy_preload_batch(vec![signal.transitions.clone()], cx);
                }
                cx.notify();
                return;
            }
        }
        self.pending_lazy_jump = None;
        if Self::execute_loaded_edge_jump(&mut sim.viewport, &signal, forward) {
            self.canvas_interaction.borrow_mut().stop_momentum();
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

    fn render_header(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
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
                .text_sm()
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
                .text_sm()
                .font_semibold()
                .child(parts.join(" · "))
                .into_any_element()
        } else {
            div()
                .id("sim-status-summary")
                .test_support()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("No simulation run yet")
                .into_any_element()
        };

        let scope_slider = has_waveform.then(|| {
            let panel = cx.weak_entity();
            multi_slider(
                "sim-scope-slider",
                vec![
                    MultiSliderOption::new(
                        SignalScopeFilter::Ports,
                        SignalScopeFilter::Ports.label(),
                        "sim-scope-ports",
                    ),
                    MultiSliderOption::new(
                        SignalScopeFilter::WithInternal,
                        SignalScopeFilter::WithInternal.label(),
                        "sim-scope-internal",
                    ),
                    MultiSliderOption::new(
                        SignalScopeFilter::All,
                        SignalScopeFilter::All.label(),
                        "sim-scope-all",
                    ),
                ],
                scope_filter,
                window,
                cx,
                move |filter, _window, cx| {
                    let _ = panel.update(cx, |this, cx| {
                        let mut sim = this.shared.simulation.borrow_mut();
                        let wave = sim.selected_waveform().cloned();
                        sim.viewport.set_scope_filter(filter, wave.as_deref());
                        this.canvas_interaction.borrow_mut().stop_momentum();
                        this.signal_scroll_y = 0.0;
                        drop(sim);
                        this.persist_layout();
                        cx.notify();
                    });
                },
            )
        });

        let chip = |id: &'static str, label: &'static str, active: bool| {
            toggle_button(id, label, active, cx).small()
        };

        let small_btn =
            |id: &'static str, label: &'static str| secondary_button(id, label, cx).small();

        let run_or_cancel = if running {
            danger_button("sim-panel-cancel", "Cancel", cx)
                .small()
                .on_click(cx.listener(|this, _, window, cx| {
                    this.defer_shell(window, cx, |shell, _, cx| {
                        shell.cancel_job(cx);
                    });
                }))
                .into_any_element()
        } else {
            primary_button("sim-panel-run-all", "Run All", cx)
                .small()
                .icon(Icon::default().path("alchitry/icons/play.svg"))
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

        PanelToolbar::new("simulation-header")
            .justify_between()
            .gap_2()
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
                    .child(
                        dropdown_button("sim-panel-simulator", sim_label, cx)
                            .small()
                            .dropdown_menu({
                                let view = view.clone();
                                move |menu, window, _cx| {
                                    menu.item(
                                        PopupMenuItem::new("Auto (Icarus default)")
                                            .checked(preferred_sim.is_none())
                                            .on_click(window.listener_for(
                                                &view,
                                                |this, _, _, cx| {
                                                    this.shared
                                                        .simulation
                                                        .borrow_mut()
                                                        .preferred_simulator = None;
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .item(
                                        PopupMenuItem::new("Icarus Verilog")
                                            .checked(preferred_sim == Some(Simulator::Icarus))
                                            .on_click(window.listener_for(
                                                &view,
                                                |this, _, _, cx| {
                                                    this.shared
                                                        .simulation
                                                        .borrow_mut()
                                                        .preferred_simulator =
                                                        Some(Simulator::Icarus);
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                    .item(
                                        PopupMenuItem::new("Verilator")
                                            .checked(preferred_sim == Some(Simulator::Verilator))
                                            .on_click(window.listener_for(
                                                &view,
                                                |this, _, _, cx| {
                                                    this.shared
                                                        .simulation
                                                        .borrow_mut()
                                                        .preferred_simulator =
                                                        Some(Simulator::Verilator);
                                                    cx.notify();
                                                },
                                            )),
                                    )
                                }
                            }),
                    )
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
                        this.children(scope_slider)
                            .child(
                                chip("sim-hide-static", "Active only", hide_static).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        let mut sim = this.shared.simulation.borrow_mut();
                                        sim.viewport.hide_static = !sim.viewport.hide_static;
                                        this.canvas_interaction.borrow_mut().stop_momentum();
                                        this.signal_scroll_y = 0.0;
                                        drop(sim);
                                        this.persist_layout();
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                dropdown_button("sim-global-radix", radix_label, cx)
                                    .small()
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
                                                            this.persist_layout();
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
                                                                this.persist_layout();
                                                                cx.notify();
                                                            },
                                                        )),
                                                );
                                            }
                                            menu
                                        }
                                    }),
                            )
                            .child({
                                let search_status = self.value_search_status(cx);
                                div()
                                    .id("sim-value-search-bar")
                                    .test_support()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .id("sim-value-search-input")
                                            .test_support()
                                            .w(px(124.0))
                                            .child(
                                                text_input(&self.value_search_input)
                                                    .small()
                                                    .cleanable(true)
                                                    .w_full(),
                                            ),
                                    )
                                    .when_some(search_status, |this, (total, current)| {
                                        let (label, color) = if total == 0 {
                                            ("Not found".to_owned(), theme.danger)
                                        } else if let Some(curr) = current {
                                            (format!("{curr}/{total}"), theme.muted_foreground)
                                        } else {
                                            (format!("{total}"), theme.muted_foreground)
                                        };
                                        this.child(
                                            div()
                                                .id("sim-value-search-status")
                                                .test_support()
                                                .aria_label(label.clone())
                                                .px_1()
                                                .font_family(theme.mono_font_family.clone())
                                                .text_xs()
                                                .text_color(color)
                                                .child(label),
                                        )
                                    })
                                    .child(
                                        secondary_icon_button(
                                            "sim-value-search-prev",
                                            IconName::ChevronUp,
                                            "Previous matching value",
                                            cx,
                                        )
                                        .small()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.jump_value_match(false, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        secondary_icon_button(
                                            "sim-value-search-next",
                                            IconName::ChevronDown,
                                            "Next matching value",
                                            cx,
                                        )
                                        .small()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.jump_value_match(true, cx);
                                            }),
                                        ),
                                    )
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_0p5()
                                    .child(small_btn("sim-zoom-out", "−").on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.canvas_interaction.borrow_mut().stop_momentum();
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
                                            this.canvas_interaction.borrow_mut().stop_momentum();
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
                                            this.canvas_interaction.borrow_mut().stop_momentum();
                                            this.shared
                                                .simulation
                                                .borrow_mut()
                                                .viewport
                                                .fit_to_duration();
                                            cx.notify();
                                        },
                                    )))
                                    .child(
                                        secondary_icon_button(
                                            "sim-prev-edge",
                                            IconName::ChevronLeft,
                                            "Previous edge",
                                            cx,
                                        )
                                        .small()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.jump_edge(false, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        secondary_icon_button(
                                            "sim-next-edge",
                                            IconName::ChevronRight,
                                            "Next edge",
                                            cx,
                                        )
                                        .small()
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.jump_edge(true, cx);
                                            }),
                                        ),
                                    ),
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
                                    .text_sm()
                                    .text_color(theme.foreground)
                                    .child(format!("t {}", format_time_ps(inspect_ps)))
                                    .when_some(delta_label, |this, delta| {
                                        this.child(
                                            div()
                                                .text_color(theme.info)
                                                .child(format!("· {delta}")),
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
                        .text_sm()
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
                            .text_sm()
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
                            .text_sm()
                            .text_color(theme.foreground)
                            .child(test_name),
                    )
                    .when(sim_time_ps > 0, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .font_family(theme.mono_font_family.clone())
                                .text_sm()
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
        let (wave, rows, inspect_ps, selected_signal_id, pinned_total, failure_time_ps) = {
            let sim = self.shared.simulation.borrow();
            let Some(entry) = sim.selected_entry() else {
                let message = match &sim.run_state {
                    SimulationRunState::Running { title } => format!("{title}…"),
                    SimulationRunState::Failed(error) => format!("Simulation failed: {error}"),
                    SimulationRunState::Cancelled => "Simulation cancelled.".to_owned(),
                    _ => {
                        "Run a Python or SystemVerilog testbench to view signals and console output."
                            .to_owned()
                    }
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
                WaveformLoadState::Loaded(wave) => Arc::clone(wave),
                WaveformLoadState::Loading => {
                    let test_name = entry.report.name.clone();
                    return div()
                        .flex()
                        .size_full()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(format!("Loading waveform for {test_name}…"))
                        .into_any_element();
                }
                WaveformLoadState::Failed(error) => {
                    let error = error.clone();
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
                        .child(
                            "No waveform file was generated for this test. Check the Console Output below.",
                        )
                        .into_any_element();
                }
            };

            let rows = self.visible_rows_cache.borrow_mut().get_or_build(
                &wave,
                &sim.viewport,
                &mut self.bit_children_cache.borrow_mut(),
            );
            let failure_time_ps = matches!(
                entry.report.status,
                TestStatus::Failed | TestStatus::Errored
            )
            .then_some(entry.report.sim_time_ps);
            (
                wave,
                rows,
                sim.viewport.inspect_time_ps(),
                sim.viewport.selected_signal_id.clone(),
                sim.viewport.pinned_signals.len(),
                failure_time_ps,
            )
        };

        let total_content_h = rows.len() as f32 * ROW_HEIGHT_PX;
        let viewport_h = f32::from(self.pin_bounds.viewport.get().size.height);
        let visible_h = if viewport_h > 1.0 { viewport_h } else { 120.0 };
        let max_scroll = (total_content_h - visible_h).max(0.0);
        self.signal_max_scroll_y.set(max_scroll);
        let scroll_y = self.signal_scroll_y.clamp(0.0, max_scroll);
        let view = cx.entity();
        let visible_pinned_count = rows
            .iter()
            .filter(|row| {
                matches!(
                    row,
                    VisibleRow::Signal {
                        pinned_index: Some(_),
                        ..
                    }
                )
            })
            .count();
        {
            let mut slots = self.pin_bounds.slots.borrow_mut();
            slots.clear();
            slots.resize(visible_pinned_count + 1, None);
        }
        let active_pin_drag = self.pin_drag.clone();

        // Virtualize left signal/value rows identically to WaveformCanvas so large
        // waveforms only build GPUI elements for the visible viewport window.
        let effective_h = if viewport_h > 1.0 { viewport_h } else { 900.0 };
        let first_visible = ((scroll_y / ROW_HEIGHT_PX).floor().max(0.0) as usize).min(rows.len());
        let visible_count = (effective_h / ROW_HEIGHT_PX).ceil() as usize + 4;
        let last_visible = first_visible.saturating_add(visible_count).min(rows.len());
        self.schedule_visible_lazy_loads(
            &wave,
            &rows,
            first_visible,
            last_visible,
            selected_signal_id.as_deref(),
            cx,
        );

        let mut visible_pin_pos = rows[..first_visible]
            .iter()
            .filter(|row| {
                matches!(
                    row,
                    VisibleRow::Signal {
                        pinned_index: Some(_),
                        ..
                    }
                )
            })
            .count();

        let mut signal_row_elements =
            Vec::with_capacity(last_visible.saturating_sub(first_visible) + 2);
        if first_visible > 0 {
            signal_row_elements.push(
                div()
                    .h(px(first_visible as f32 * ROW_HEIGHT_PX))
                    .flex_none()
                    .into_any_element(),
            );
        }
        for (row_idx, row) in rows
            .iter()
            .enumerate()
            .take(last_visible)
            .skip(first_visible)
        {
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
                                this.persist_layout();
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
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .child(label.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_sm()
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
                    signed,
                    pinned_index,
                    is_pinned,
                    is_bit_slice,
                    enum_table,
                    ..
                } => {
                    let sig_id = signal.id.clone();
                    let sig_id_for_expand = signal.id.clone();
                    let sig_id_for_pin = signal.id.clone();
                    let sig_id_for_menu = signal.id.clone();
                    let sig_for_dblclick = Arc::clone(signal);
                    let sig_for_menu = Arc::clone(signal);
                    let is_pinned = *is_pinned;
                    let is_bit_slice = *is_bit_slice;
                    let pinned_index = *pinned_index;
                    let row_has_children = *has_children;
                    let row_expanded = *expanded;
                    let row_is_bit_expandable = *has_children && signal.children.is_empty();
                    let indent = (*depth as f32) * 12.0 + 6.0;
                    let is_selected = selected_signal_id.as_deref() == Some(signal.id.as_str());
                    let is_being_dragged = active_pin_drag
                        .as_ref()
                        .zip(pinned_index)
                        .is_some_and(|(drag, idx)| drag.from_index == idx);
                    let row_bg = if is_selected {
                        theme.primary.alpha(0.10)
                    } else if row_idx % 2 == 1 {
                        theme.muted.alpha(0.16)
                    } else {
                        transparent_black()
                    };
                    let is_loaded = signal.is_loaded();
                    let is_clock = signal.is_clock_without_loading();
                    let is_static = is_loaded && signal.is_static();
                    let (dir_glyph, dir_color) = match signal.role_without_loading() {
                        SignalRole::Clock => ("∿", theme.muted_foreground),
                        SignalRole::Input => ("→", theme.info),
                        SignalRole::Output => ("←", theme.primary),
                        SignalRole::InOut => ("⇄", rgb(0xb87be8).into()),
                        SignalRole::Internal => ("·", theme.success.alpha(0.85)),
                    };
                    let (live_value, value_tooltip, value_color) = if !is_loaded {
                        ("Loading…".to_owned(), None, theme.muted_foreground)
                    } else {
                        let active_val = signal.value_at(inspect_ps);
                        let decoded_enum = active_val.as_ref().and_then(|val| {
                            (*radix == ValueRadix::Enum)
                                .then(|| enum_table.as_deref().and_then(|t| t.decode_value(val)))
                                .flatten()
                        });
                        let formatted = active_val
                            .as_ref()
                            .map(|val| val.format_with_enum(*radix, *signed, enum_table.as_deref()))
                            .unwrap_or_else(|| "—".to_owned());
                        let tooltip = active_val.as_ref().and_then(|val| {
                            let state_name = decoded_enum?;
                            let raw_hex = val.format(ValueRadix::Hex, *signed);
                            let raw_dec = val.format(ValueRadix::UnsignedDec, *signed);
                            Some(format!("{state_name} ({raw_hex} · {raw_dec})"))
                        });
                        let value_has_x = active_val.is_some_and(|val| val.has_x());
                        let color = if value_has_x {
                            theme.danger
                        } else if decoded_enum.is_some() {
                            theme.primary
                        } else if is_static && !is_clock {
                            theme.muted_foreground
                        } else {
                            theme.foreground
                        };
                        (formatted, tooltip, color)
                    };
                    let name_color = if is_static && !is_clock {
                        theme.muted_foreground
                    } else {
                        theme.foreground
                    };
                    let width_tag = (signal.bits > 1).then(|| format!("[{}]", signal.bits));
                    let current_override = self
                        .shared
                        .simulation
                        .borrow()
                        .viewport
                        .radix_overrides
                        .get(&signal.id)
                        .copied();
                    let view_for_menu = view.clone();

                    let pin_bounds_observer = pinned_index.map(|pin_idx| {
                        let slot_idx = visible_pin_pos;
                        visible_pin_pos += 1;
                        let is_last = visible_pin_pos == visible_pinned_count;
                        let rows_reg = self.pin_bounds.rows.clone();
                        let slots_reg = self.pin_bounds.slots.clone();
                        BoundsObserver::new(move |bounds| {
                            rows_reg.borrow_mut().insert(pin_idx, bounds);
                            let mut slots = slots_reg.borrow_mut();
                            if let Some(slot) = slots.get_mut(slot_idx) {
                                *slot = Some(Bounds::new(
                                    bounds.origin,
                                    size(bounds.size.width, px(1.0)),
                                ));
                            }
                            if is_last && let Some(slot) = slots.get_mut(slot_idx + 1) {
                                *slot = Some(Bounds::new(
                                    point(bounds.origin.x, bounds.origin.y + bounds.size.height),
                                    size(bounds.size.width, px(1.0)),
                                ));
                            }
                        })
                    });

                    let drag_handle = pinned_index.map(|pin_idx| {
                        let drag_name = signal.name.clone();
                        div()
                            .id(("sim-pinned-drag-handle", pin_idx))
                            .test_support()
                            .flex_none()
                            .w(px(12.0))
                            .h(px(16.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_grab()
                            .text_xs()
                            .text_color(theme.muted_foreground.alpha(0.7))
                            .hover(|this| this.text_color(theme.foreground))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    let viewport_bounds = this.pin_bounds.viewport.get();
                                    let row_bounds = this
                                        .pin_bounds
                                        .rows
                                        .borrow()
                                        .get(&pin_idx)
                                        .copied()
                                        .unwrap_or_else(|| {
                                            Bounds::new(
                                                event.position,
                                                size(px(200.0), px(ROW_HEIGHT_PX)),
                                            )
                                        });
                                    this.pin_drag = Some(PinnedDragState {
                                        from_index: pin_idx,
                                        signal_name: drag_name.clone(),
                                        current_y: f32::from(
                                            row_bounds.origin.y - viewport_bounds.origin.y,
                                        ),
                                        grab_offset_y: f32::from(
                                            event.position.y - row_bounds.origin.y,
                                        ),
                                        active_slot: None,
                                    });
                                    cx.notify();
                                }),
                            )
                            .child("⋮⋮")
                    });

                    let mut value_el = div()
                        .id(("sim-signal-value", row_idx))
                        .test_support()
                        .flex_none()
                        .max_w(px(96.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .font_family(theme.mono_font_family.clone())
                        .text_sm()
                        .text_color(value_color)
                        .child(live_value);
                    if let Some(tip) = value_tooltip {
                        value_el = value_el.tooltip(move |window, cx| {
                            crate::ui::labs_tooltip(tip.clone(), window, cx)
                        });
                    }

                    signal_row_elements.push(
                        div()
                            .id(("sim-signal-row", row_idx))
                            .test_support()
                            .relative()
                            .h(px(ROW_HEIGHT_PX))
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl(px(indent))
                            .pr_1p5()
                            .bg(row_bg)
                            .when(is_being_dragged, |this| this.opacity(0.35))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.shared
                                    .simulation
                                    .borrow_mut()
                                    .viewport
                                    .selected_signal_id = Some(sig_id.clone());
                                if event.click_count() >= 2 {
                                    this.jump_to_signal_source(&sig_for_dblclick, window, cx);
                                }
                                cx.notify();
                            }))
                            .context_menu(move |menu, window, cx| {
                                let sig_id_pin = sig_id_for_menu.clone();
                                let pin_label = if is_pinned {
                                    "Unpin Signal"
                                } else {
                                    "Pin Signal"
                                };
                                let mut menu = menu.item(PopupMenuItem::new(pin_label).on_click(
                                    window.listener_for(&view_for_menu, move |this, _, _, cx| {
                                        this.toggle_pin_signal(&sig_id_pin, cx);
                                    }),
                                ));
                                if row_has_children {
                                    let sig_id_toggle = sig_id_for_menu.clone();
                                    let expand_label = match (row_expanded, row_is_bit_expandable) {
                                        (true, true) => "Collapse Bits",
                                        (false, true) => "Expand Bits",
                                        (true, false) => "Collapse Children",
                                        (false, false) => "Expand Children",
                                    };
                                    menu = menu.item(PopupMenuItem::new(expand_label).on_click(
                                        window.listener_for(
                                            &view_for_menu,
                                            move |this, _, _, cx| {
                                                let mut sim = this.shared.simulation.borrow_mut();
                                                if !sim
                                                    .viewport
                                                    .expanded_signals
                                                    .remove(&sig_id_toggle)
                                                {
                                                    sim.viewport
                                                        .expanded_signals
                                                        .insert(sig_id_toggle.clone());
                                                }
                                                drop(sim);
                                                this.persist_layout();
                                                cx.notify();
                                            },
                                        ),
                                    ));
                                }
                                if let Some(pin_idx) = pinned_index {
                                    if pin_idx > 0 {
                                        menu = menu.item(
                                            PopupMenuItem::new("Move Pinned Up").on_click(
                                                window.listener_for(
                                                    &view_for_menu,
                                                    move |this, _, _, cx| {
                                                        this.move_pinned_signal_up(pin_idx, cx);
                                                    },
                                                ),
                                            ),
                                        );
                                    }
                                    if pin_idx + 1 < pinned_total {
                                        menu = menu.item(
                                            PopupMenuItem::new("Move Pinned Down").on_click(
                                                window.listener_for(
                                                    &view_for_menu,
                                                    move |this, _, _, cx| {
                                                        this.move_pinned_signal_down(pin_idx, cx);
                                                    },
                                                ),
                                            ),
                                        );
                                    }
                                }
                                if view_for_menu
                                    .read(cx)
                                    .resolve_signal_source(&sig_for_menu)
                                    .is_some()
                                {
                                    let sig_jump = Arc::clone(&sig_for_menu);
                                    menu =
                                        menu.item(PopupMenuItem::new("Jump to Source").on_click(
                                            window.listener_for(
                                                &view_for_menu,
                                                move |this, _, window, cx| {
                                                    this.jump_to_signal_source(
                                                        &sig_jump, window, cx,
                                                    );
                                                },
                                            ),
                                        ));
                                }
                                if !is_bit_slice {
                                    let sig_id_auto = sig_id_for_menu.clone();
                                    menu = menu.separator().item(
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
                                                    this.persist_layout();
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
                                                        this.persist_layout();
                                                        cx.notify();
                                                    },
                                                )),
                                        );
                                    }
                                }
                                menu
                            })
                            .children(pin_bounds_observer)
                            .children(drag_handle)
                            .child(if *has_children {
                                let chevron = if *expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                };
                                div()
                                    .id(("sim-signal-expand", row_idx))
                                    .test_support()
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
                                        this.persist_layout();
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
                                    .text_sm()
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
                                    .text_sm()
                                    .text_color(name_color)
                                    .child(signal.name.clone()),
                            )
                            .when_some(width_tag, |this, tag| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_sm()
                                        .text_color(theme.muted_foreground.alpha(0.75))
                                        .child(tag),
                                )
                            })
                            .child(value_el)
                            .child(
                                div()
                                    .id(("sim-signal-pin", row_idx))
                                    .test_support()
                                    .flex_none()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(if is_pinned {
                                        theme.primary
                                    } else {
                                        theme.muted_foreground.alpha(0.45)
                                    })
                                    .hover(|this| this.text_color(theme.primary))
                                    .tooltip(move |window, cx| {
                                        let msg = if is_pinned {
                                            "Unpin signal"
                                        } else {
                                            "Pin signal"
                                        };
                                        crate::ui::labs_tooltip(msg, window, cx)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_pin_signal(&sig_id_for_pin, cx);
                                    }))
                                    .child(if is_pinned { "★" } else { "☆" }),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        if last_visible < rows.len() {
            signal_row_elements.push(
                div()
                    .h(px((rows.len() - last_visible) as f32 * ROW_HEIGHT_PX))
                    .flex_none()
                    .into_any_element(),
            );
        }

        let panel_for_change = cx.entity().downgrade();
        let on_change = Rc::new(move |cx: &mut App| {
            let _ = panel_for_change.update(cx, |_, cx| cx.notify());
        });

        let panel_for_scroll = cx.entity().downgrade();
        let on_scroll_y = Rc::new(move |delta_y: f32, cx: &mut App| -> bool {
            panel_for_scroll
                .update(cx, |this, cx| {
                    let max_scroll = this.signal_max_scroll_y.get();
                    let old = this.signal_scroll_y.clamp(0.0, max_scroll);
                    let next = (old + delta_y).clamp(0.0, max_scroll);
                    this.signal_scroll_y = next;
                    let moved = (next - old).abs() > 1e-4;
                    if moved {
                        cx.notify();
                    }
                    moved
                })
                .unwrap_or(false)
        });

        let drag_session_listener = self.pin_drag.is_some().then(|| {
            let panel_move = cx.entity().downgrade();
            let panel_up = cx.entity().downgrade();
            DragSessionListener::new(
                move |pointer_y, _, cx| {
                    let _ = panel_move.update(cx, |this, cx| {
                        let viewport_bounds = this.pin_bounds.viewport.get();
                        let slots = this.pin_bounds.slots.borrow();
                        if let Some(drag) = this.pin_drag.as_mut() {
                            drag.current_y = f32::from(pointer_y - viewport_bounds.origin.y)
                                - drag.grab_offset_y;
                            drag.active_slot =
                                pick_drop_slot(f32::from(pointer_y), &slots, drag.active_slot);
                            cx.notify();
                        }
                    });
                },
                move |_, cx| {
                    let _ = panel_up.update(cx, |this, cx| {
                        if let Some(drag) = this.pin_drag.take() {
                            if let Some(slot) = drag.active_slot {
                                this.reorder_pinned_signal(drag.from_index, slot, cx);
                            } else {
                                cx.notify();
                            }
                        }
                    });
                },
            )
        });

        let drop_indicator_overlay = active_pin_drag.as_ref().and_then(|drag| {
            let slot = drag.active_slot?;
            let viewport_bounds = self.pin_bounds.viewport.get();
            let slot_bounds = self
                .pin_bounds
                .slots
                .borrow()
                .get(slot)
                .copied()
                .flatten()?;
            let top_y = f32::from(slot_bounds.origin.y - viewport_bounds.origin.y);
            Some(
                div()
                    .absolute()
                    .left_1()
                    .right_1()
                    .top(px(top_y - 1.0))
                    .h(px(2.0))
                    .rounded_full()
                    .bg(theme.primary),
            )
        });

        let drag_preview_overlay = active_pin_drag.as_ref().map(|drag| {
            div()
                .absolute()
                .left_1()
                .right_1()
                .top(px(drag.current_y))
                .h(px(ROW_HEIGHT_PX))
                .px_2()
                .flex()
                .items_center()
                .gap_1p5()
                .rounded_sm()
                .bg(theme.muted)
                .border_1()
                .border_color(theme.primary)
                .opacity(DRAG_ALPHA)
                .font_family(theme.mono_font_family.clone())
                .text_sm()
                .text_color(theme.foreground)
                .child("★")
                .child(drag.signal_name.clone())
        });

        let viewport_bounds_cell = self.pin_bounds.viewport.clone();
        let signal_list_pane = div()
            .id("sim-signal-list-pane")
            .test_support()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.background)
            .overflow_hidden()
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                this.canvas_interaction.borrow_mut().stop_momentum();
                let delta = event.delta.pixel_delta(px(26.0));
                let max_scroll = this.signal_max_scroll_y.get();
                let old = this.signal_scroll_y.clamp(0.0, max_scroll);
                this.signal_scroll_y = (old - f32::from(delta.y)).clamp(0.0, max_scroll);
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
                        text_input(&self.filter_input)
                            .small()
                            .cleanable(true)
                            .w_full(),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .overflow_hidden()
                    .child(BoundsObserver::new(move |bounds| {
                        viewport_bounds_cell.set(bounds);
                    }))
                    .child(
                        div()
                            .w_full()
                            .relative()
                            .top(px(-scroll_y))
                            .flex()
                            .flex_col()
                            .children(signal_row_elements),
                    )
                    .children(drop_indicator_overlay)
                    .children(drag_preview_overlay)
                    .children(drag_session_listener),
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
            .child(
                resizable_panel().child(
                    div()
                        .id("sim-waveform-pane")
                        .test_support()
                        .size_full()
                        .overflow_hidden()
                        .child(canvas),
                ),
            );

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
        let palette = {
            let theme = cx.theme();
            (
                theme.danger,
                theme.warning,
                theme.success,
                theme.foreground,
                theme.muted_foreground,
            )
        };

        let (filter, line_wrap, test_key, source_sig, text, decorations, line_meta) = {
            let sim = self.shared.simulation.borrow();
            let filter = sim.console_filter;
            let line_wrap = sim.console_line_wrap;
            let test_key = Some((sim.run_id, sim.selected_test));
            let source_sig = if let Some(entry) = sim.selected_entry() {
                let total_bytes = entry
                    .console_lines
                    .iter()
                    .map(|l| l.text.len())
                    .sum::<usize>();
                (entry.console_lines.len(), total_bytes)
            } else {
                let total_bytes = sim.run_log.iter().map(String::len).sum::<usize>();
                (sim.run_log.len(), total_bytes)
            };

            if self.console_last_wrap == line_wrap
                && self.console_last_test_key == test_key
                && self.console_last_filter == filter
                && self.console_last_palette == Some(palette)
                && self.console_last_source_sig == Some(source_sig)
            {
                return;
            }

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

            (
                filter,
                line_wrap,
                test_key,
                source_sig,
                text,
                decorations,
                line_meta,
            )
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
        self.console_last_source_sig = Some(source_sig);
    }

    fn render_console_section(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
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

        let panel = cx.weak_entity();
        let filter_slider = multi_slider_compact(
            "sim-console-filter-slider",
            vec![
                MultiSliderOption::new(
                    ConsoleFilter::All,
                    ConsoleFilter::All.label(),
                    "sim-console-all",
                ),
                MultiSliderOption::new(
                    ConsoleFilter::Errors,
                    ConsoleFilter::Errors.label(),
                    "sim-console-errors",
                ),
                MultiSliderOption::new(
                    ConsoleFilter::Raw,
                    ConsoleFilter::Raw.label(),
                    "sim-console-raw",
                ),
            ],
            filter,
            window,
            cx,
            move |target, _window, cx| {
                let _ = panel.update(cx, |this, cx| {
                    this.shared.simulation.borrow_mut().console_filter = target;
                    cx.notify();
                });
            },
        );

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
                    .text_sm()
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(header_title),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(filter_slider)
                    .child(
                        icon_button(
                            "sim-console-collapse",
                            if self.console_collapsed {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            },
                            if self.console_collapsed {
                                "Expand Console"
                            } else {
                                "Collapse Console"
                            },
                        )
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
                            .text_sm()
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
                                    subtle_danger_button(
                                        "sim-jump-failure-time",
                                        format!("@ {}", format_time_ps(t_ps)),
                                        cx,
                                    )
                                    .small()
                                    .on_click(cx.listener(
                                        move |this, _, _, cx| {
                                            this.canvas_interaction.borrow_mut().stop_momentum();
                                            this.shared
                                                .simulation
                                                .borrow_mut()
                                                .viewport
                                                .jump_to_time(t_ps);
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .when_some(location, |this, (path, line)| {
                                let file_label = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("test")
                                    .to_owned();
                                this.child(
                                    secondary_button(
                                        "sim-jump-failure-loc",
                                        format!("{file_label}:{line}"),
                                        cx,
                                    )
                                    .small()
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.open_source_location(
                                                path.clone(),
                                                line,
                                                window,
                                                cx,
                                            );
                                        },
                                    )),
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
            .text_sm()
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
                        this.canvas_interaction.borrow_mut().stop_momentum();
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
        self.ensure_waveform_index_fresh(cx);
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
                .child(self.render_console_section(window, cx))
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
                                .child(self.render_console_section(window, cx)),
                        ),
                )
                .into_any_element()
        };

        let header = self.render_header(window, cx);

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
                this.canvas_interaction.borrow_mut().stop_momentum();
                this.shared
                    .simulation
                    .borrow_mut()
                    .viewport
                    .zoom_around(0.5, 0.68);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SimZoomOut, _, cx| {
                this.canvas_interaction.borrow_mut().stop_momentum();
                this.shared
                    .simulation
                    .borrow_mut()
                    .viewport
                    .zoom_around(0.5, 1.45);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SimFitWaveform, _, cx| {
                this.canvas_interaction.borrow_mut().stop_momentum();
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
            .on_action(cx.listener(|this, _: &SimValueSearchPrev, _, cx| {
                this.jump_value_match(false, cx);
            }))
            .on_action(cx.listener(|this, _: &SimValueSearchNext, _, cx| {
                this.jump_value_match(true, cx);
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
                    this.canvas_interaction.borrow_mut().stop_momentum();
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
            .child(header)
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
