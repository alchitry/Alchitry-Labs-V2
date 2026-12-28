mod clock_relationships;

use std::{cell::Cell, collections::BTreeSet, ops::Range, path::Path, rc::Rc};

use alchitry_build::{
    ResolvedLucidLocation, TimingCheckType, TimingDiagnosisKind, TimingHistoryEntry, TimingHopKind,
    TimingPath, TimingStatus, TimingSummary, TimingToolchain, path_hotspot_key,
    read_timing_history,
};
use alchitry_diagnostics::FileId;
use alchitry_project::{
    Language,
    constraints::{ConstraintFile, ConstraintSet, PortDirection, TopPorts, check_acf},
};
use clock_relationships::{
    ClockPairEntry, ClockRelationState, collect_clock_pairs, mark_port_untimed_in_acf,
    normalize_clock_name, set_clock_pair_async_in_acf, untimed_port_quickfix_target,
};
use gpui_kit::{
    base::{ElementExt, SelectableText, StyledExt, TestSupportExt, TextSelection},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    ui::{
        MultiSliderOption, SmoothScrollExt, SmoothScrollHandle, SmoothUniformListExt,
        SmoothUniformListScrollHandle, fading_tab_close_button, multi_slider, multi_slider_compact,
        smooth_vertical_scroll_region, tab_close_button, toggle_button,
    },
    workspace::{BuildState, SharedWorkspace, TimingEditorHighlight, WorkspaceShell},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TimingTab {
    #[default]
    Overview,
    Paths,
    Hotspots,
    History,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CheckFilter {
    All,
    #[default]
    Setup,
    Hold,
    PulseWidth,
}

impl CheckFilter {
    fn matches(self, kind: TimingCheckType) -> bool {
        match self {
            Self::All => true,
            Self::Setup => matches!(kind, TimingCheckType::Setup | TimingCheckType::Recovery),
            Self::Hold => matches!(kind, TimingCheckType::Hold | TimingCheckType::Removal),
            Self::PulseWidth => kind == TimingCheckType::PulseWidth,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PathSort {
    #[default]
    Slack,
    Delay,
    Levels,
    RoutePct,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedTimingHistoryKey {
    dir: std::path::PathBuf,
    mtime: Option<std::time::SystemTime>,
    len: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TimingSummaryKey {
    ptr: usize,
    paths_len: usize,
    clocks_len: usize,
    wns_bits: Option<u64>,
    whs_bits: Option<u64>,
    status: TimingStatus,
    constraints_met: bool,
}

impl TimingSummaryKey {
    fn of(timing: &TimingSummary) -> Self {
        Self {
            ptr: std::ptr::from_ref(timing) as usize,
            paths_len: timing.paths.len(),
            clocks_len: timing.clocks.len(),
            wns_bits: timing.wns_ns.map(f64::to_bits),
            whs_bits: timing.whs_ns().map(f64::to_bits),
            status: timing.status,
            constraints_met: timing.constraints_met,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedLiveConstraintsKey {
    generation: u64,
    board: Option<alchitry_boards::Board>,
    acf_revisions: Vec<(FileId, u64)>,
}

struct CachedLiveConstraints {
    key: CachedLiveConstraintsKey,
    constraints: Rc<Option<ConstraintSet>>,
    top_ports: Rc<Option<TopPorts>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedClockPairsKey {
    constraints_key: Option<CachedLiveConstraintsKey>,
    timing_key: Option<TimingSummaryKey>,
}

struct CachedClockPairs {
    key: CachedClockPairsKey,
    all_pairs: Rc<Vec<ClockPairEntry>>,
    relevant_pairs: Rc<Vec<ClockPairEntry>>,
}

struct CachedOverviewDiagnoses {
    timing_key: TimingSummaryKey,
    items: Rc<Vec<(String, String)>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SyncedHighlightKey {
    timing_key: Option<TimingSummaryKey>,
    resolved_slot: Option<usize>,
    enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CachedFilteredPathsKey {
    timing_ptr: usize,
    query: String,
    check_filter: CheckFilter,
    failing_only: bool,
    clock_filter: Option<String>,
    sort_by: PathSort,
}

pub(crate) struct TimingPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
    pub(crate) shell: WeakEntity<WorkspaceShell>,
    pub(crate) title_hovered: Rc<Cell<bool>>,
    tab_group: Option<WeakEntity<TabGroup>>,
    active_tab: TimingTab,
    check_filter: CheckFilter,
    failing_only: bool,
    clock_filter: Option<String>,
    sort_by: PathSort,
    show_all_clock_pairs: bool,
    highlight_in_editor: bool,
    selected_path_index: Option<usize>,
    baseline_history_index: Option<usize>,
    cached_timing: Option<(TimingSummaryKey, Rc<TimingSummary>)>,
    cached_live_constraints: Option<CachedLiveConstraints>,
    cached_clock_pairs: Option<CachedClockPairs>,
    cached_overview_diagnoses: Option<CachedOverviewDiagnoses>,
    cached_filtered_paths: Option<(CachedFilteredPathsKey, Rc<Vec<usize>>)>,
    cached_history: Option<(CachedTimingHistoryKey, Rc<Vec<TimingHistoryEntry>>)>,
    cached_history_build_key: Option<Option<TimingSummaryKey>>,
    last_synced_highlight: Option<SyncedHighlightKey>,
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    main_scroll: SmoothScrollHandle,
    header_scroll: SmoothScrollHandle,
    tab_bar_scroll: SmoothScrollHandle,
    paths_filter_scroll: SmoothScrollHandle,
    clocks_table_scroll: SmoothScrollHandle,
    clock_rel_table_scroll: SmoothScrollHandle,
    clock_interactions_scroll: SmoothScrollHandle,
    hops_table_scroll: SmoothScrollHandle,
    history_table_scroll: SmoothScrollHandle,
    clocks_list_scroll: SmoothUniformListScrollHandle,
    clock_rel_list_scroll: SmoothUniformListScrollHandle,
    paths_list_scroll: SmoothUniformListScrollHandle,
    path_detail_scroll: SmoothScrollHandle,
    path_from_scroll: SmoothScrollHandle,
    path_to_scroll: SmoothScrollHandle,
    status_notice: Option<String>,
    ignore_next_panel_focus: bool,
}

impl EventEmitter<PanelEvent> for TimingPanel {}

impl Focusable for TimingPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for TimingPanel {
    fn panel_name(&self) -> &'static str {
        "TimingAnalyzerPanel"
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

impl Panel for TimingPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let entity_id = cx.entity_id();
        let close_visible = self.title_hovered.get();
        let shell = self.shell.clone();

        let dot_color = self.current_timing().map(|timing| match timing.status {
            TimingStatus::Failed => theme.danger,
            TimingStatus::MetWithWarning => theme.warning,
            TimingStatus::Met => theme.success,
            TimingStatus::Unknown => {
                if timing.is_failed() {
                    theme.danger
                } else if timing.constraints_met {
                    theme.success
                } else {
                    theme.muted_foreground
                }
            }
        });

        div()
            .id("timing-analyzer-tab-title")
            .flex()
            .items_center()
            .gap(rems(0.45))
            .children(dot_color.map(|color| {
                div()
                    .w(px(7.0))
                    .h(px(7.0))
                    .rounded_full()
                    .bg(color)
                    .into_any_element()
            }))
            .child("Timing Analyzer")
            .child(fading_tab_close_button(
                ("timing-analyzer-tab-close-fade", entity_id.as_u64()),
                close_visible,
                tab_close_button(("close-timing-analyzer-tab", entity_id.as_u64()), cx).on_click(
                    cx.listener(move |_, _, window, cx| {
                        cx.stop_propagation();
                        let shell = shell.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                shell.close_timing_panel(entity_id, window, cx);
                            });
                        });
                    }),
                ),
            ))
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl TimingPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter paths…"));
        let search_subscription = cx.subscribe(&search_input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.paths_list_scroll
                    .scroll_to_item(0, ScrollStrategy::Top);
                this.sync_editor_highlight_current(cx);
                cx.notify();
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            title_hovered: Rc::new(Cell::new(false)),
            tab_group: None,
            active_tab: TimingTab::Overview,
            check_filter: CheckFilter::Setup,
            failing_only: false,
            clock_filter: None,
            sort_by: PathSort::Slack,
            show_all_clock_pairs: false,
            highlight_in_editor: false,
            selected_path_index: None,
            baseline_history_index: None,
            cached_timing: None,
            cached_live_constraints: None,
            cached_clock_pairs: None,
            cached_overview_diagnoses: None,
            cached_filtered_paths: None,
            cached_history: None,
            cached_history_build_key: None,
            last_synced_highlight: None,
            search_input,
            _search_subscription: search_subscription,
            main_scroll: SmoothScrollHandle::default(),
            header_scroll: SmoothScrollHandle::default(),
            tab_bar_scroll: SmoothScrollHandle::default(),
            paths_filter_scroll: SmoothScrollHandle::default(),
            clocks_table_scroll: SmoothScrollHandle::default(),
            clock_rel_table_scroll: SmoothScrollHandle::default(),
            clock_interactions_scroll: SmoothScrollHandle::default(),
            hops_table_scroll: SmoothScrollHandle::default(),
            history_table_scroll: SmoothScrollHandle::default(),
            clocks_list_scroll: SmoothUniformListScrollHandle::new(),
            clock_rel_list_scroll: SmoothUniformListScrollHandle::new(),
            paths_list_scroll: SmoothUniformListScrollHandle::new(),
            path_detail_scroll: SmoothScrollHandle::default(),
            path_from_scroll: SmoothScrollHandle::default(),
            path_to_scroll: SmoothScrollHandle::default(),
            status_notice: None,
            ignore_next_panel_focus: false,
        }
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    fn current_timing_key(&self) -> Option<TimingSummaryKey> {
        let last_build = self.shared.last_build.borrow();
        match last_build.as_ref() {
            Some(BuildState::Succeeded {
                timing: Some(t), ..
            })
            | Some(BuildState::Previous {
                timing: Some(t), ..
            }) => Some(TimingSummaryKey::of(t)),
            _ => None,
        }
    }

    pub(crate) fn current_timing(&mut self) -> Option<Rc<TimingSummary>> {
        let last_build = self.shared.last_build.borrow();
        let timing = match last_build.as_ref() {
            Some(BuildState::Succeeded {
                timing: Some(t), ..
            })
            | Some(BuildState::Previous {
                timing: Some(t), ..
            }) => t,
            _ => {
                self.cached_timing = None;
                self.cached_filtered_paths = None;
                return None;
            }
        };
        let key = TimingSummaryKey::of(timing);
        if let Some((cached_key, cached_rc)) = &self.cached_timing
            && *cached_key == key
        {
            return Some(cached_rc.clone());
        }
        let rc = Rc::new(timing.clone());
        self.cached_timing = Some((key, rc.clone()));
        self.cached_filtered_paths = None;
        Some(rc)
    }

    fn live_constraints_and_ports(&mut self) -> (Rc<Option<ConstraintSet>>, Rc<Option<TopPorts>>) {
        let generation = self.shared.generation.get();
        let board = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                self.cached_live_constraints = None;
                return (Rc::new(None), Rc::new(None));
            };
            session.info.board
        };
        let acf_revisions: Vec<(FileId, u64)> = {
            let docs = self.shared.documents.borrow();
            docs.iter()
                .filter(|doc| doc.language == Language::Acf)
                .map(|doc| (doc.id, doc.revision))
                .collect()
        };
        let key = CachedLiveConstraintsKey {
            generation,
            board,
            acf_revisions,
        };
        if let Some(cached) = &self.cached_live_constraints
            && cached.key == key
        {
            return (cached.constraints.clone(), cached.top_ports.clone());
        }
        let top_ports = {
            let session = self.shared.session.borrow();
            session
                .as_ref()
                .and_then(|session| session.analysis.top_ports())
        };
        let files: Vec<ConstraintFile> = {
            let docs = self.shared.documents.borrow();
            docs.iter()
                .filter(|doc| doc.language == Language::Acf)
                .map(|doc| ConstraintFile {
                    file: doc.id,
                    path: doc.path.clone(),
                    text: doc.text.clone(),
                    library: doc.read_only,
                })
                .collect()
        };
        let set = if files.is_empty() {
            None
        } else {
            let (set, _) = check_acf(&files, board, top_ports.as_ref());
            Some(set)
        };
        let set_rc = Rc::new(set);
        let ports_rc = Rc::new(top_ports);
        self.cached_live_constraints = Some(CachedLiveConstraints {
            key,
            constraints: set_rc.clone(),
            top_ports: ports_rc.clone(),
        });
        (set_rc, ports_rc)
    }

    fn toggle_clock_pair_async(
        &mut self,
        clk_a: String,
        clk_b: String,
        make_async: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                let target_file = if !make_async {
                    // When removing async, look for an existing writable ACF file containing a matching clock_group.
                    let docs = shell.shared.documents.borrow();
                    docs.iter()
                        .find(|doc| {
                            doc.language == Language::Acf
                                && !doc.read_only
                                && set_clock_pair_async_in_acf(&doc.text, &clk_a, &clk_b, false)
                                    != doc.text
                        })
                        .map(|doc| doc.id)
                } else {
                    None
                };
                let Some(file_id) =
                    target_file.or_else(|| shell.ensure_writable_acf_file(window, cx))
                else {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.status_notice = Some(
                            "Could not find or create a writable .acf file in this project."
                                .to_owned(),
                        );
                        cx.notify();
                    });
                    return;
                };
                let existing_text = {
                    let docs = shell.shared.documents.borrow();
                    let Some(doc) = docs.get(file_id) else {
                        return;
                    };
                    if doc.read_only {
                        let _ = panel_entity.update(cx, |panel, cx| {
                            panel.status_notice =
                                Some("Cannot edit read-only library constraint file.".to_owned());
                            cx.notify();
                        });
                        return;
                    }
                    doc.text.clone()
                };
                let new_text =
                    set_clock_pair_async_in_acf(&existing_text, &clk_a, &clk_b, make_async);
                if new_text == existing_text {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.status_notice = Some(if make_async {
                            format!("{clk_a} and {clk_b} are already marked asynchronous.")
                        } else {
                            format!(
                                "{clk_a} and {clk_b} are defined in a read-only constraint file."
                            )
                        });
                        cx.notify();
                    });
                    return;
                }
                let action_msg = if make_async {
                    format!("Marked {clk_a} ↔ {clk_b} asynchronous in ACF (rebuild to verify)")
                } else {
                    format!("Set {clk_a} ↔ {clk_b} back to Timed in ACF (rebuild to verify)")
                };
                shell.apply_acf_document_edit(file_id, new_text, action_msg.clone(), window, cx);
                shell.open_timing_panel(window, cx);
                let _ = panel_entity.update(cx, |panel, cx| {
                    panel.status_notice = Some(action_msg);
                    cx.notify();
                });
            });
        });
    }

    fn mark_port_untimed(
        &mut self,
        port_name: String,
        direction: PortDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shell = self.shell.clone();
        let panel_entity = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let _ = shell.update(cx, |shell, cx| {
                // Prefer the writable ACF file that already declares `pin <port_name>`.
                let matching_writable = {
                    let docs = shell.shared.documents.borrow();
                    docs.iter()
                        .find(|doc| {
                            doc.language == Language::Acf
                                && !doc.read_only
                                && acf_syntax::parse(&doc.text).tree().pins().any(|pin| {
                                    pin.port().is_some_and(|p| {
                                        p.segments().first().is_some_and(|s| s.name == port_name)
                                    })
                                })
                        })
                        .map(|doc| doc.id)
                };
                let Some(file_id) =
                    matching_writable.or_else(|| shell.ensure_writable_acf_file(window, cx))
                else {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.status_notice = Some(
                            "Could not find or create a writable .acf file in this project."
                                .to_owned(),
                        );
                        cx.notify();
                    });
                    return;
                };
                let existing_text = {
                    let docs = shell.shared.documents.borrow();
                    let Some(doc) = docs.get(file_id) else {
                        return;
                    };
                    if doc.read_only {
                        return;
                    }
                    doc.text.clone()
                };
                let new_text = mark_port_untimed_in_acf(&existing_text, &port_name, direction);
                if new_text == existing_text {
                    let _ = panel_entity.update(cx, |panel, cx| {
                        panel.status_notice =
                            Some(format!("Port `{port_name}` is already marked untimed."));
                        cx.notify();
                    });
                    return;
                }
                let action_msg =
                    format!("Marked port `{port_name}` UNTIMED in ACF (rebuild to verify)");
                shell.apply_acf_document_edit(file_id, new_text, action_msg.clone(), window, cx);
                shell.open_timing_panel(window, cx);
                let _ = panel_entity.update(cx, |panel, cx| {
                    panel.status_notice = Some(action_msg);
                    cx.notify();
                });
            });
        });
    }

    fn cached_clock_pairs(
        &mut self,
        timing: Option<&TimingSummary>,
    ) -> (Rc<Vec<ClockPairEntry>>, Rc<Vec<ClockPairEntry>>) {
        let (constraints, _) = self.live_constraints_and_ports();
        let key = CachedClockPairsKey {
            constraints_key: self.cached_live_constraints.as_ref().map(|c| c.key.clone()),
            timing_key: timing.map(TimingSummaryKey::of),
        };
        if let Some(cached) = &self.cached_clock_pairs
            && cached.key == key
        {
            return (cached.all_pairs.clone(), cached.relevant_pairs.clone());
        }
        let all = collect_clock_pairs(constraints.as_ref().as_ref(), timing);
        let relevant: Vec<ClockPairEntry> = all
            .iter()
            .filter(|pair| pair.is_relevant)
            .cloned()
            .collect();
        let all_rc = Rc::new(all);
        let relevant_rc = Rc::new(relevant);
        self.cached_clock_pairs = Some(CachedClockPairs {
            key,
            all_pairs: all_rc.clone(),
            relevant_pairs: relevant_rc.clone(),
        });
        (all_rc, relevant_rc)
    }

    fn cached_overview_diagnoses(&mut self, timing: &TimingSummary) -> Rc<Vec<(String, String)>> {
        let key = TimingSummaryKey::of(timing);
        if let Some(cached) = &self.cached_overview_diagnoses
            && cached.timing_key == key
        {
            return cached.items.clone();
        }
        let mut diag_items: Vec<(String, String)> = Vec::new();
        for path in &timing.paths {
            for diag in &path.diagnoses {
                if !diag_items.iter().any(|(t, _)| t == &diag.badge) {
                    diag_items.push((diag.badge.clone(), diag.suggestion.clone()));
                }
            }
        }
        let items = Rc::new(diag_items);
        self.cached_overview_diagnoses = Some(CachedOverviewDiagnoses {
            timing_key: key,
            items: items.clone(),
        });
        items
    }

    fn render_clock_relationship_row(
        i: usize,
        pair: &ClockPairEntry,
        panel: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let fg = theme.foreground;
        let danger = theme.danger;
        let info = theme.info;
        let warning = theme.warning;
        let mono = theme.mono_font_family.clone();

        let is_async = pair.state == ClockRelationState::Asynchronous;
        let is_exclusive = pair.state == ClockRelationState::Exclusive;
        let badge_color = match pair.state {
            ClockRelationState::Timed if pair.unsafe_cdc => danger,
            ClockRelationState::Timed => info,
            ClockRelationState::Asynchronous => warning,
            ClockRelationState::Exclusive => muted_fg,
        };
        let wns_color = slack_color(pair.interaction_wns_ns, theme);
        let clk_a = pair.clock_a.clone();
        let clk_b = pair.clock_b.clone();
        let control = if is_exclusive {
            div()
                .h(px(24.))
                .flex()
                .items_center()
                .whitespace_nowrap()
                .text_color(muted_fg)
                .child("Exclusive in ACF")
                .into_any_element()
        } else {
            multi_slider_compact(
                SharedString::from(format!("timing-clock-rel-slider-{i}")),
                vec![
                    MultiSliderOption {
                        value: false,
                        label: "Timed".into(),
                        tooltip: Some("Analyze timing paths between these two clocks".into()),
                        id: ElementId::Name(format!("timing-clock-rel-timed-{i}").into()),
                    },
                    MultiSliderOption {
                        value: true,
                        label: "Async".into(),
                        tooltip: Some(
                            "Mark these clocks asynchronous (`clock_group async` in ACF)".into(),
                        ),
                        id: ElementId::Name(format!("timing-clock-rel-async-{i}").into()),
                    },
                ],
                is_async,
                window,
                cx,
                move |make_async, window, cx| {
                    if make_async == is_async {
                        return;
                    }
                    let _ = panel.update(cx, |this, cx| {
                        this.toggle_clock_pair_async(
                            clk_a.clone(),
                            clk_b.clone(),
                            make_async,
                            window,
                            cx,
                        );
                    });
                },
            )
        };
        let full_pair = format!("{} ↔ {}", pair.clock_a, pair.clock_b);
        let display_pair = condense_path_pair_with_sep(&pair.clock_a, &pair.clock_b, " ↔ ", 64);
        let pair_tooltip =
            (display_pair != full_pair || full_pair.chars().count() > 36).then_some(full_pair);
        div()
            .id(("timing-clock-rel-row", i))
            .test_support()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(border.alpha(0.5))
            .text_xs()
            .child(
                div()
                    .id(("timing-clock-rel-pair", i))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .cursor_text()
                    .font_family(mono.clone())
                    .text_color(fg)
                    .when_some(pair_tooltip, |el, tip| {
                        el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    })
                    .child(SelectableText::new(
                        ("timing-clock-rel-pair-txt", i),
                        display_pair,
                    )),
            )
            .child(
                div()
                    .w(px(110.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .id(SharedString::from(format!("timing-clock-rel-badge-{i}")))
                            .test_support()
                            .aria_label(pair.state.label())
                            .flex()
                            .items_center()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .bg(badge_color.alpha(0.14))
                            .text_color(badge_color)
                            .font_medium()
                            .whitespace_nowrap()
                            .cursor_text()
                            .child(SelectableText::new(
                                ("timing-clock-rel-state-txt", i),
                                pair.state.label(),
                            )),
                    ),
            )
            .child(
                div()
                    .w(px(85.))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .cursor_text()
                    .font_family(mono)
                    .text_color(wns_color)
                    .child(SelectableText::new(
                        ("timing-clock-rel-wns-txt", i),
                        fmt_slack(pair.interaction_wns_ns),
                    )),
            )
            .child(
                div()
                    .w(px(132.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(control),
            )
            .into_any_element()
    }

    fn render_clock_relationships(
        &self,
        all_pairs: &Rc<Vec<ClockPairEntry>>,
        relevant_pairs: &Rc<Vec<ClockPairEntry>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if all_pairs.is_empty() {
            return None;
        }
        const INLINE_ROW_LIMIT: usize = 20;

        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let panel = cx.weak_entity();

        let total_count = all_pairs.len();
        let hidden_count = total_count.saturating_sub(relevant_pairs.len());
        let visible_pairs = if self.show_all_clock_pairs {
            all_pairs.clone()
        } else {
            relevant_pairs.clone()
        };

        let table_body: AnyElement = if visible_pairs.is_empty() {
            div()
                .px_3()
                .py_2()
                .text_xs()
                .text_color(muted_fg)
                .child(format!(
                    "No interacting or user-defined clock pairs across {total_count} internal clock pairs. Enable \"Show all {total_count} pairs\" to inspect non-interacting pairs."
                ))
                .into_any_element()
        } else if visible_pairs.len() <= INLINE_ROW_LIMIT {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .children(visible_pairs.iter().enumerate().map(|(i, pair)| {
                    Self::render_clock_relationship_row(i, pair, panel.clone(), window, cx)
                }))
                .into_any_element()
        } else {
            let pairs_for_list = visible_pairs.clone();
            let panel_for_list = panel.clone();
            let list = uniform_list(
                "timing-clock-rel-list",
                visible_pairs.len(),
                cx.processor(move |_this, range: Range<usize>, window, cx| {
                    let mut items = Vec::with_capacity(range.len());
                    for i in range {
                        if let Some(pair) = pairs_for_list.get(i) {
                            items.push(Self::render_clock_relationship_row(
                                i,
                                pair,
                                panel_for_list.clone(),
                                window,
                                cx,
                            ));
                        }
                    }
                    items
                }),
            )
            .size_full()
            .smooth_scroll_uniform_list(&self.clock_rel_list_scroll);

            div()
                .id("timing-clock-rel-list-region")
                .w_full()
                .h(px(360.))
                .relative()
                .overflow_hidden()
                .child(list)
                .vertical_scrollbar(self.clock_rel_list_scroll.scroll_handle())
                .into_any_element()
        };

        Some(
            div()
                .id("timing-clock-relationships-section")
                .test_support()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .whitespace_nowrap()
                                        .child("Clock Relationships"),
                                )
                                .when(hidden_count > 0, |row| {
                                    row.child(
                                        toggle_button(
                                            "timing-clock-rel-show-all",
                                            format!("Show all {total_count} pairs"),
                                            self.show_all_clock_pairs,
                                        )
                                        .xsmall()
                                        .tooltip(format!(
                                            "Include {hidden_count} non-interacting internal clock pairs"
                                        ))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_all_clock_pairs = !this.show_all_clock_pairs;
                                            this.clock_rel_list_scroll
                                                .scroll_to_item(0, ScrollStrategy::Top);
                                            cx.notify();
                                        })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("Clocks default to Timed; mark unrelated domains Async or use async_fifo"),
                        ),
                )
                .child(horizontal_scroll_table(
                    "timing-clock-rel-table-scroll",
                    &self.clock_rel_table_scroll,
                    px(580.),
                    border,
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_1p5()
                                .bg(muted)
                                .border_b_1()
                                .border_color(border)
                                .text_xs()
                                .font_semibold()
                                .text_color(muted_fg)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(180.))
                                        .whitespace_nowrap()
                                        .child("Clock Pair"),
                                )
                                .child(
                                    div()
                                        .w(px(110.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Relationship"),
                                )
                                .child(
                                    div()
                                        .w(px(85.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("WNS"),
                                )
                                .child(
                                    div()
                                        .w(px(132.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Mode"),
                                ),
                        )
                        .child(table_body),
                ))
                .into_any_element(),
        )
    }

    fn build_directory(&self) -> Option<std::path::PathBuf> {
        self.shared.session.borrow().as_ref().map(|session| {
            session
                .info
                .path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("build")
        })
    }

    fn refresh_history_entries(&mut self) -> Rc<Vec<TimingHistoryEntry>> {
        let Some(dir) = self.build_directory() else {
            self.cached_history = None;
            self.cached_history_build_key = None;
            return Rc::new(Vec::new());
        };
        let build_key = self.current_timing_key();
        // Skip filesystem stat on every scroll frame when neither the build nor the project directory
        // changed and we aren't actively viewing the History tab.
        if self.active_tab != TimingTab::History
            && self.cached_history_build_key == Some(build_key)
            && let Some((cached_key, entries)) = &self.cached_history
            && cached_key.dir == dir
        {
            return entries.clone();
        }
        let meta = std::fs::metadata(dir.join("timing_history.json")).ok();
        let key = CachedTimingHistoryKey {
            dir: dir.clone(),
            mtime: meta.as_ref().and_then(|m| m.modified().ok()),
            len: meta.as_ref().map(std::fs::Metadata::len),
        };
        let needs_reload = self
            .cached_history
            .as_ref()
            .is_none_or(|(cached_key, _)| cached_key != &key);
        if needs_reload {
            let entries = read_timing_history(&dir);
            if self
                .baseline_history_index
                .is_some_and(|idx| idx >= entries.len())
            {
                self.baseline_history_index = None;
            }
            self.cached_history = Some((key, Rc::new(entries)));
        }
        self.cached_history_build_key = Some(build_key);
        self.cached_history
            .as_ref()
            .map(|(_, entries)| entries.clone())
            .unwrap_or_else(|| Rc::new(Vec::new()))
    }

    fn sync_editor_highlight_current(&mut self, cx: &mut Context<Self>) {
        let timing = self.current_timing();
        self.sync_editor_highlight(timing.as_ref(), cx);
    }

    fn sync_editor_highlight(
        &mut self,
        timing: Option<&Rc<TimingSummary>>,
        cx: &mut Context<Self>,
    ) {
        if !self.highlight_in_editor {
            self.last_synced_highlight = Some(SyncedHighlightKey {
                timing_key: None,
                resolved_slot: None,
                enabled: false,
            });
            if self.shared.timing_highlight.borrow().is_some() {
                *self.shared.timing_highlight.borrow_mut() = None;
                self.notify_shell(cx);
            }
            return;
        }
        let timing_key = timing.map(|t| TimingSummaryKey::of(t));
        let resolved_slot = timing.and_then(|t| self.resolve_selected_path_index(t, cx));
        let key = SyncedHighlightKey {
            timing_key,
            resolved_slot,
            enabled: true,
        };
        if self.last_synced_highlight == Some(key) {
            return;
        }
        self.last_synced_highlight = Some(key);
        let next = timing
            .and_then(|t| resolved_slot.and_then(|i| t.paths.get(i)))
            .map(TimingEditorHighlight::from_path);
        let changed = *self.shared.timing_highlight.borrow() != next;
        if changed {
            *self.shared.timing_highlight.borrow_mut() = next;
            self.notify_shell(cx);
        }
    }

    fn select_path(&mut self, path_index: usize, cx: &mut Context<Self>) {
        self.selected_path_index = Some(path_index);
        self.path_from_scroll.reset_to_origin();
        self.path_to_scroll.reset_to_origin();
        self.hops_table_scroll.reset_to_origin();
        self.sync_editor_highlight_current(cx);
        cx.notify();
    }

    fn toggle_editor_highlight(&mut self, cx: &mut Context<Self>) {
        self.highlight_in_editor = !self.highlight_in_editor;
        self.sync_editor_highlight_current(cx);
        cx.notify();
    }

    fn notify_shell(&self, cx: &mut Context<Self>) {
        let shell = self.shell.clone();
        cx.defer(move |cx| {
            let _ = shell.update(cx, |shell, cx| {
                shell.notify_panels(cx);
                cx.notify();
            });
        });
    }

    fn filtered_path_indices(&mut self, timing: &Rc<TimingSummary>, query: &str) -> Rc<Vec<usize>> {
        let normalized_query = query.trim().to_ascii_lowercase();
        let key = CachedFilteredPathsKey {
            timing_ptr: Rc::as_ptr(timing) as usize,
            query: normalized_query.clone(),
            check_filter: self.check_filter,
            failing_only: self.failing_only,
            clock_filter: self.clock_filter.clone(),
            sort_by: self.sort_by,
        };
        if let Some((cached_key, cached_indices)) = &self.cached_filtered_paths
            && *cached_key == key
        {
            return cached_indices.clone();
        }

        let query_with_dots = normalized_query.replace('/', ".");
        let query_with_slashes = normalized_query.replace('.', "/");
        let text_matches = |text: &str| {
            let lower = text.to_ascii_lowercase();
            lower.contains(&normalized_query)
                || lower.contains(&query_with_dots)
                || lower.contains(&query_with_slashes)
        };
        let loc_matches = |loc: &ResolvedLucidLocation| {
            text_matches(&loc.display)
                || loc.module.as_deref().is_some_and(text_matches)
                || loc.file.as_deref().is_some_and(text_matches)
                || (!loc.instance_path.is_empty() && text_matches(&loc.instance_path.join(".")))
        };
        let mut indices: Vec<usize> = timing
            .paths
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                if !self.check_filter.matches(p.check_type) {
                    return None;
                }
                if self.failing_only && !p.is_failing() {
                    return None;
                }
                if let Some(clk) = &self.clock_filter {
                    let matches_clk = p.launch_clock.as_deref() == Some(clk.as_str())
                        || p.capture_clock.as_deref() == Some(clk.as_str());
                    if !matches_clk {
                        return None;
                    }
                }
                if !normalized_query.is_empty() {
                    let matches_endpoint_or_hop = text_matches(p.display_source())
                        || text_matches(p.display_destination())
                        || text_matches(&p.source)
                        || text_matches(&p.destination)
                        || text_matches(&path_hotspot_key(p))
                        || p.source_lucid.as_ref().is_some_and(&loc_matches)
                        || p.destination_lucid.as_ref().is_some_and(&loc_matches)
                        || p.hops.iter().any(|h| {
                            text_matches(&h.resource) || h.lucid.as_ref().is_some_and(&loc_matches)
                        });
                    if !matches_endpoint_or_hop {
                        return None;
                    }
                }
                Some(i)
            })
            .collect();

        indices.sort_by(|&ai, &bi| {
            let a = &timing.paths[ai];
            let b = &timing.paths[bi];
            match self.sort_by {
                PathSort::Slack => a
                    .slack_ns
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.slack_ns.unwrap_or(f64::INFINITY)),
                PathSort::Delay => b
                    .data_path_delay_ns
                    .unwrap_or(0.0)
                    .total_cmp(&a.data_path_delay_ns.unwrap_or(0.0)),
                PathSort::Levels => b
                    .logic_levels
                    .unwrap_or(0)
                    .cmp(&a.logic_levels.unwrap_or(0)),
                PathSort::RoutePct => b
                    .route_percent()
                    .unwrap_or(0.0)
                    .total_cmp(&a.route_percent().unwrap_or(0.0)),
            }
        });
        let rc = Rc::new(indices);
        self.cached_filtered_paths = Some((key, rc.clone()));
        rc
    }

    fn resolve_selected_path_index(
        &mut self,
        timing: &Rc<TimingSummary>,
        cx: &App,
    ) -> Option<usize> {
        let query = self.search_input.read(cx).value().to_string();
        let indices = self.filtered_path_indices(timing, &query);
        self.selected_path_index
            .and_then(|idx| {
                indices
                    .iter()
                    .copied()
                    .find(|&i| timing.paths.get(i).is_some_and(|p| p.index == idx))
            })
            .or_else(|| indices.first().copied())
    }

    fn find_file_id_for_lucid_path(&self, lucid_file: &str) -> Option<FileId> {
        if lucid_file.is_empty() {
            return None;
        }
        let target_norm = lucid_file.replace('\\', "/");
        let documents = self.shared.documents.borrow();
        let root = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|s| s.info.path.parent().map(Path::to_path_buf));
        for doc in documents.iter() {
            let doc_norm = doc.path.to_string_lossy().replace('\\', "/");
            if doc_norm == target_norm || doc_norm.ends_with(&format!("/{target_norm}")) {
                return Some(doc.id);
            }
            if let Some(root) = &root
                && let Ok(rel) = doc.path.strip_prefix(root)
                && rel.to_string_lossy().replace('\\', "/") == target_norm
            {
                return Some(doc.id);
            }
        }
        None
    }

    fn jump_to_lucid_location(
        &mut self,
        loc: &ResolvedLucidLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(lucid_file) = loc.file.as_deref().filter(|f| !f.is_empty()) else {
            self.status_notice = Some(format!(
                "No source file location recorded for `{}`.",
                loc.display
            ));
            cx.notify();
            return;
        };
        if let Some(file_id) = self.find_file_id_for_lucid_path(lucid_file) {
            let offset = loc.start.unwrap_or(0) as usize;
            let shell = self.shell.clone();
            window.defer(cx, move |window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.open_file_at_offset(file_id, offset, window, cx);
                });
            });
            self.status_notice = None;
        } else {
            self.status_notice = Some(format!(
                "Could not locate source file `{lucid_file}` in the open project.",
            ));
            cx.notify();
        }
    }

    fn jump_to_lucid_file(
        &mut self,
        lucid_file: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(file_id) = self.find_file_id_for_lucid_path(lucid_file) {
            let shell = self.shell.clone();
            window.defer(cx, move |window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.open_file(file_id, window, cx);
                });
            });
            self.status_notice = None;
        } else {
            self.status_notice = Some(format!(
                "Could not locate source file `{lucid_file}` in the open project."
            ));
            cx.notify();
        }
    }

    fn render_header(&self, timing: Option<&TimingSummary>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;

        let (badge_label, badge_color) = match timing {
            Some(t) => match t.status {
                TimingStatus::Failed => ("Timing Failed", theme.danger),
                TimingStatus::MetWithWarning => ("Marginal Timing", theme.warning),
                TimingStatus::Met => ("Timing Met", theme.success),
                TimingStatus::Unknown => {
                    if t.is_failed() {
                        ("Timing Failed", theme.danger)
                    } else if t.constraints_met {
                        ("Timing Met", theme.success)
                    } else {
                        ("Unconstrained", muted_fg)
                    }
                }
            },
            None => ("No Timing Report", muted_fg),
        };

        let subtitle =
            timing.map(|t| format!("{} · {}", t.toolchain.label(), t.report_stage.label()));

        let has_vivado_dcp = timing.and_then(|t| t.checkpoint_path.as_ref()).cloned();
        let is_nextpnr = timing.is_some_and(|t| {
            matches!(
                t.toolchain,
                TimingToolchain::NextpnrIce40 | TimingToolchain::NextpnrXilinx
            )
        });
        let raw_report = timing.and_then(|t| t.raw_report_paths.first()).cloned();

        let shell_for_high = self.shell.clone();
        let shell_for_seed = self.shell.clone();
        let shell_for_vivado = self.shell.clone();
        let shell_for_raw = self.shell.clone();

        let highlight_active = self.highlight_in_editor;
        let has_timing = timing.is_some();

        let header_content = div()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .px_4()
            .py_2()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_2()
                    .whitespace_nowrap()
                    .child(
                        div()
                            .id("timing-panel-status-badge")
                            .test_support()
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(badge_color.alpha(0.55))
                            .bg(badge_color.alpha(0.14))
                            .text_xs()
                            .font_semibold()
                            .text_color(badge_color)
                            .cursor_text()
                            .child(SelectableText::new("timing-panel-status-txt", badge_label)),
                    )
                    .children(subtitle.map(|text| {
                        div()
                            .id("timing-panel-toolchain-badge")
                            .test_support()
                            .text_xs()
                            .text_color(muted_fg)
                            .cursor_text()
                            .child(SelectableText::new("timing-panel-toolchain-txt", text))
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .whitespace_nowrap()
                    .when(has_timing, |bar| {
                        bar.child(
                            toggle_button(
                                "timing-highlight-toggle",
                                "Highlight in Editor",
                                highlight_active,
                            )
                            .small()
                            .tooltip(
                                "Highlight the selected timing path's source, hops, and destination in open editors",
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_editor_highlight(cx);
                            })),
                        )
                    })
                    .when_some(raw_report, |bar, path| {
                        bar.child(
                            Button::new("timing-open-raw-report")
                                .small()
                                .outline()
                                .label("Raw Report")
                                .on_click(move |_, window, cx| {
                                    let shell = shell_for_raw.clone();
                                    let path = path.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.open_external_report_file(&path, window, cx);
                                        });
                                    });
                                }),
                        )
                    })
                    .child(
                        Button::new("timing-retry-high-effort")
                            .small()
                            .outline()
                            .label("High Effort Build")
                            .tooltip(
                                "Rebuild with aggressive timing-closure optimization directives",
                            )
                            .on_click(move |_, window, cx| {
                                let shell = shell_for_high.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = shell.update(cx, |shell, cx| {
                                        shell.start_high_effort_build(window, cx);
                                    });
                                });
                            }),
                    )
                    // Backend-specific action slot
                    .when_some(has_vivado_dcp, |bar, dcp| {
                        bar.child(
                            Button::new("timing-open-in-vivado")
                                .small()
                                .primary()
                                .label("Open in Vivado")
                                .tooltip(
                                    "Open build/routed.dcp directly in Vivado GUI for schematic & timing inspection",
                                )
                                .on_click(move |_, window, cx| {
                                    let shell = shell_for_vivado.clone();
                                    let dcp = dcp.clone();
                                    window.defer(cx, move |_window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.open_vivado_checkpoint(&dcp, cx);
                                        });
                                    });
                                }),
                        )
                    })
                    .when(is_nextpnr, |bar| {
                        bar.child(
                            Button::new("timing-retry-nextpnr-seed")
                                .small()
                                .primary()
                                .label("Retry Seed")
                                .tooltip("Re-run nextpnr place & route with a fresh random seed")
                                .on_click(move |_, window, cx| {
                                    let shell = shell_for_seed.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.start_nextpnr_retry_seed(window, cx);
                                        });
                                    });
                                }),
                        )
                    }),
            );

        horizontal_toolbar_bar(
            "timing-header-scroll",
            &self.header_scroll,
            theme.tab_bar,
            border,
            header_content,
        )
    }

    fn render_tab_bar(
        &self,
        timing: Option<&TimingSummary>,
        history_count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let bg = theme.background;

        let path_count = timing.map_or(0, |t| t.paths.len());
        let hotspot_count = timing.map_or(0, |t| t.module_hotspots.len());
        let panel = cx.weak_entity();

        let options = vec![
            MultiSliderOption {
                value: TimingTab::Overview,
                label: "Overview".into(),
                tooltip: Some("Overview, clocks, and clock relationships".into()),
                id: ElementId::Name("timing-tab-overview".into()),
            },
            MultiSliderOption {
                value: TimingTab::Paths,
                label: format!("Paths ({path_count})").into(),
                tooltip: Some("Inspect failing and critical timing paths".into()),
                id: ElementId::Name("timing-tab-paths".into()),
            },
            MultiSliderOption {
                value: TimingTab::Hotspots,
                label: format!("Hotspots ({hotspot_count})").into(),
                tooltip: Some("Modules contributing the most negative slack".into()),
                id: ElementId::Name("timing-tab-hotspots".into()),
            },
            MultiSliderOption {
                value: TimingTab::History,
                label: format!("History ({history_count})").into(),
                tooltip: Some("Compare timing across recent builds".into()),
                id: ElementId::Name("timing-tab-history".into()),
            },
        ];

        let slider = multi_slider(
            "timing-tabs-slider",
            options,
            self.active_tab,
            window,
            cx,
            move |tab, _window, cx| {
                let _ = panel.update(cx, |this, cx| {
                    if this.active_tab != tab {
                        this.active_tab = tab;
                        cx.notify();
                    }
                });
            },
        );

        let tab_bar_content = div()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .items_center()
            .px_4()
            .py_1p5()
            .child(div().flex_none().child(slider));

        horizontal_toolbar_bar(
            "timing-tab-bar-scroll",
            &self.tab_bar_scroll,
            bg,
            border,
            tab_bar_content,
        )
    }

    fn render_marginal_banner(&self, timing: &TimingSummary, cx: &App) -> Option<AnyElement> {
        let warning = timing.marginal_warning.as_ref()?;
        let theme = cx.theme();
        Some(
            div()
                .id("timing-marginal-warning-banner")
                .test_support()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .flex()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .rounded_sm()
                .border_1()
                .border_color(theme.warning.alpha(0.6))
                .bg(theme.warning.alpha(0.12))
                .child(
                    div().flex_shrink_0().child(
                        Icon::new(IconName::TriangleAlert)
                            .size(rems(1.0))
                            .text_color(theme.warning),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .cursor_text()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.warning)
                                .child(SelectableText::new(
                                    "timing-marginal-title-txt",
                                    "Marginal Timing — Post-Route Physical Optimization Required",
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(SelectableText::new(
                                    "timing-marginal-body-txt",
                                    warning.clone(),
                                )),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_overview(
        &mut self,
        timing: &Rc<TimingSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        let metric_card = |id: &'static str,
                           title: &'static str,
                           primary_val: String,
                           secondary_val: String,
                           accent: Hsla,
                           tip: &'static str| {
            div()
                .id(id)
                .test_support()
                .flex_1()
                .min_w(px(140.))
                .overflow_hidden()
                .p_3()
                .rounded_sm()
                .border_1()
                .border_color(border)
                .bg(muted)
                .flex()
                .flex_col()
                .gap_1()
                .cursor_text()
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(SelectableText::new((id, 0usize), title)),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_base()
                        .font_semibold()
                        .font_family(mono.clone())
                        .text_color(accent)
                        .child(SelectableText::new((id, 1usize), primary_val)),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .font_family(mono.clone())
                        .text_color(muted_fg)
                        .child(SelectableText::new((id, 2usize), secondary_val)),
                )
        };

        let setup_color = slack_color(timing.wns_ns, theme);
        let hold_color = slack_color(timing.whs_ns(), theme);
        let pw_color = slack_color(timing.wpws_ns(), theme);
        let failing_total = timing.total_failing_endpoints();
        let failing_color = if failing_total > 0 {
            theme.danger
        } else {
            theme.success
        };

        let cards = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(metric_card(
                "timing-metric-setup",
                "Setup (WNS / TNS)",
                fmt_slack(timing.wns_ns),
                format!("TNS: {}", fmt_slack(timing.tns_ns)),
                setup_color,
                "Worst Negative Slack and Total Negative Slack for setup timing checks",
            ))
            .child(metric_card(
                "timing-metric-hold",
                "Hold (WHS / THS)",
                fmt_slack(timing.whs_ns()),
                format!("THS: {}", fmt_slack(timing.ths_ns())),
                hold_color,
                "Worst Hold Slack and Total Hold Slack (— when toolchain does not report hold)",
            ))
            .child(metric_card(
                "timing-metric-pw",
                "Pulse Width (WPWS)",
                fmt_slack(timing.wpws_ns()),
                "Min period / pulse".to_owned(),
                pw_color,
                "Worst Pulse Width Slack (— when toolchain does not report pulse width)",
            ))
            .child(if timing.has_multiple_clocks() {
                metric_card(
                    "timing-metric-fmax",
                    "Clock Domains",
                    format!("{} clocks", timing.clocks.len()),
                    "See per-clock Fmax below".to_owned(),
                    theme.foreground,
                    "Multiple clock domains detected; inspect per-clock Fmax in the Clock Domains table below",
                )
            } else {
                metric_card(
                    "timing-metric-fmax",
                    "Est. Fmax",
                    timing
                        .estimated_fmax_mhz()
                        .map(|f| format!("{f:.1} MHz"))
                        .unwrap_or_else(|| "—".to_owned()),
                    timing
                        .period_ns
                        .filter(|p| *p > 0.0)
                        .map(|p| 1000.0 / p)
                        .or_else(|| {
                            timing
                                .clocks
                                .iter()
                                .min_by(|a, b| {
                                    a.wns_ns
                                        .unwrap_or(f64::INFINITY)
                                        .total_cmp(&b.wns_ns.unwrap_or(f64::INFINITY))
                                })
                                .and_then(|c| c.target_mhz())
                        })
                        .map(|t| format!("Target: {t:.1} MHz"))
                        .unwrap_or_else(|| "Target: —".to_owned()),
                    theme.foreground,
                    "Estimated maximum operating frequency on the clock domain",
                )
            })
            .child(metric_card(
                "timing-metric-failing",
                "Failing Endpoints",
                failing_total.to_string(),
                format!("{} paths captured", timing.paths.len()),
                failing_color,
                "Total failing timing endpoints across setup, hold, and pulse width",
            ));

        // Clocks table
        const INLINE_CLOCK_LIMIT: usize = 20;
        let render_clock_row =
            |i: usize, clk: &alchitry_build::ClockTiming, theme: &gpui_kit::component::Theme| {
                let row_color = slack_color(clk.wns_ns, theme);
                let display_name = condense_middle(&clk.name, 56);
                let name_tooltip = (display_name != clk.name || clk.name.chars().count() > 36)
                    .then(|| clk.name.clone());
                div()
                    .id(("timing-clock-row", i))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(theme.border.alpha(0.5))
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .cursor_text()
                    .child(
                        div()
                            .id(("timing-clock-name", i))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(theme.foreground)
                            .when_some(name_tooltip, |el, tip| {
                                el.tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                })
                            })
                            .child(SelectableText::new(
                                ("timing-clk-name-txt", i),
                                display_name,
                            )),
                    )
                    .child(
                        div()
                            .w(px(90.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(theme.muted_foreground)
                            .child(SelectableText::new(
                                ("timing-clk-target-txt", i),
                                clk.target_mhz()
                                    .map(|m| format!("{m:.1} MHz"))
                                    .unwrap_or_else(|| "—".to_owned()),
                            )),
                    )
                    .child(
                        div()
                            .w(px(95.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(theme.foreground)
                            .child(SelectableText::new(
                                ("timing-clk-fmax-txt", i),
                                clk.estimated_fmax_mhz()
                                    .map(|m| format!("{m:.1} MHz"))
                                    .unwrap_or_else(|| "—".to_owned()),
                            )),
                    )
                    .child(
                        div()
                            .w(px(85.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(row_color)
                            .child(SelectableText::new(
                                ("timing-clk-wns-txt", i),
                                fmt_slack(clk.wns_ns),
                            )),
                    )
                    .child(
                        div()
                            .w(px(85.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(slack_color(clk.whs_ns, theme))
                            .child(SelectableText::new(
                                ("timing-clk-whs-txt", i),
                                fmt_slack(clk.whs_ns),
                            )),
                    )
                    .child(
                        div()
                            .w(px(70.))
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(theme.muted_foreground)
                            .child(SelectableText::new(
                                ("timing-clk-failing-txt", i),
                                clk.failing_endpoints
                                    .map(|f| f.to_string())
                                    .unwrap_or_else(|| "—".to_owned()),
                            )),
                    )
            };

        let clocks_section = if timing.clocks.is_empty() {
            div()
                .text_xs()
                .text_color(muted_fg)
                .child("No per-clock timing table reported by toolchain.")
        } else {
            let clocks_body: AnyElement = if timing.clocks.len() <= INLINE_CLOCK_LIMIT {
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .children(
                        timing
                            .clocks
                            .iter()
                            .enumerate()
                            .map(|(i, clk)| render_clock_row(i, clk, theme)),
                    )
                    .into_any_element()
            } else {
                let timing_for_clocks = timing.clone();
                let list = uniform_list(
                    "timing-clocks-list",
                    timing.clocks.len(),
                    cx.processor(move |_this, range: Range<usize>, _window, cx| {
                        let theme = cx.theme();
                        let mut items = Vec::with_capacity(range.len());
                        for i in range {
                            if let Some(clk) = timing_for_clocks.clocks.get(i) {
                                items.push(render_clock_row(i, clk, theme));
                            }
                        }
                        items
                    }),
                )
                .size_full()
                .smooth_scroll_uniform_list(&self.clocks_list_scroll);

                div()
                    .id("timing-clocks-list-region")
                    .w_full()
                    .h(px(320.))
                    .relative()
                    .overflow_hidden()
                    .child(list)
                    .vertical_scrollbar(self.clocks_list_scroll.scroll_handle())
                    .into_any_element()
            };

            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_semibold().child("Clock Domains"))
                .child(horizontal_scroll_table(
                    "timing-clocks-table-scroll",
                    &self.clocks_table_scroll,
                    px(650.),
                    border,
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_3()
                                .py_1p5()
                                .bg(muted)
                                .border_b_1()
                                .border_color(border)
                                .text_xs()
                                .font_semibold()
                                .text_color(muted_fg)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(160.))
                                        .whitespace_nowrap()
                                        .child("Clock"),
                                )
                                .child(
                                    div()
                                        .w(px(90.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Target"),
                                )
                                .child(
                                    div()
                                        .w(px(95.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Est. Fmax"),
                                )
                                .child(
                                    div()
                                        .w(px(85.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("WNS"),
                                )
                                .child(
                                    div()
                                        .w(px(85.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("WHS"),
                                )
                                .child(
                                    div()
                                        .w(px(70.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Failing"),
                                ),
                        )
                        .child(clocks_body),
                ))
        };

        // Top diagnoses across failing paths (cached per build)
        let diag_items = self.cached_overview_diagnoses(timing);
        let theme = cx.theme();
        let warning_color = theme.warning;
        let fg_color = theme.foreground;
        let danger_color = theme.danger;
        let success_color = theme.success;
        let diagnoses_section = (!diag_items.is_empty()).then(|| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_sm().font_semibold().child("Automated Diagnosis"))
                .children(
                    diag_items
                        .iter()
                        .enumerate()
                        .map(|(i, (title, suggestion))| {
                            div()
                                .w_full()
                                .min_w_0()
                                .overflow_hidden()
                                .p_2p5()
                                .rounded_sm()
                                .border_1()
                                .border_color(warning_color.alpha(0.45))
                                .bg(warning_color.alpha(0.08))
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .cursor_text()
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(warning_color)
                                        .child(SelectableText::new(
                                            ("timing-ov-diag-title", i),
                                            title.clone(),
                                        )),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(fg_color)
                                        .child(SelectableText::new(
                                            ("timing-ov-diag-body", i),
                                            suggestion.clone(),
                                        )),
                                )
                        }),
                )
        });

        // Clock interactions
        let interactions_section = (!timing.clock_interactions.is_empty()).then(|| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_semibold().child("Clock Interactions"))
                .child(horizontal_scroll_table(
                    "timing-clock-interactions-scroll",
                    &self.clock_interactions_scroll,
                    px(520.),
                    border,
                    div().w_full().min_w_0().flex().flex_col().children(
                        timing
                            .clock_interactions
                            .iter()
                            .take(12)
                            .enumerate()
                            .map(|(i, ci)| {
                                let color = if ci.unsafe_cdc {
                                    danger_color
                                } else {
                                    success_color
                                };
                                let full_pair = format!("{} → {}", ci.from_clock, ci.to_clock);
                                let display_pair =
                                    condense_path_pair(&ci.from_clock, &ci.to_clock, 64);
                                let pair_tooltip = (display_pair != full_pair
                                    || full_pair.chars().count() > 36)
                                    .then_some(full_pair);
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .px_3()
                                    .py_1()
                                    .when(i > 0, |r| r.border_t_1().border_color(border.alpha(0.5)))
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .cursor_text()
                                    .child(
                                        div()
                                            .id(("timing-clock-interaction-pair", i))
                                            .flex_1()
                                            .min_w(px(200.))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .when_some(pair_tooltip, |el, tip| {
                                                el.tooltip(move |window, cx| {
                                                    Tooltip::new(tip.clone()).build(window, cx)
                                                })
                                            })
                                            .child(SelectableText::new(
                                                ("timing-ci-pair-txt", i),
                                                display_pair,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap_3()
                                            .whitespace_nowrap()
                                            .child(SelectableText::new(
                                                ("timing-ci-wns-txt", i),
                                                fmt_slack(ci.wns_ns),
                                            ))
                                            .child(div().text_color(color).child(
                                                SelectableText::new(
                                                    ("timing-ci-constraint-txt", i),
                                                    ci.inter_clock_constraints.clone(),
                                                ),
                                            )),
                                    )
                            }),
                    ),
                ))
        });

        // Check timing warnings
        let warnings_section = (!timing.check_warnings.is_empty()).then(|| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child("Constraint & Check-Timing Warnings"),
                )
                .children(timing.check_warnings.iter().enumerate().map(|(i, warn)| {
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(warning_color.alpha(0.4))
                        .bg(warning_color.alpha(0.06))
                        .text_xs()
                        .cursor_text()
                        .child(div().flex_1().min_w_0().child(SelectableText::new(
                            ("timing-warn-msg-txt", i),
                            format!("{}: {}", warn.kind, warn.summary),
                        )))
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .font_family(mono.clone())
                                .text_color(warning_color)
                                .child(SelectableText::new(
                                    ("timing-warn-count-txt", i),
                                    warn.count.to_string(),
                                )),
                        )
                }))
        });

        let (all_pairs, relevant_pairs) = self.cached_clock_pairs(Some(timing));
        let relationships_section =
            self.render_clock_relationships(&all_pairs, &relevant_pairs, window, cx);

        smooth_vertical_scroll_region(
            "timing-overview-scroll-region",
            "timing-overview-scroll",
            &self.main_scroll,
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_4()
                .p_4()
                .children(self.render_marginal_banner(timing, cx))
                .child(cards)
                .child(clocks_section)
                .children(relationships_section)
                .children(diagnoses_section)
                .children(interactions_section)
                .children(warnings_section),
        )
        .flex_1()
        .min_w_0()
        .min_h_0()
        .into_any_element()
    }

    fn render_paths(
        &mut self,
        timing: &Rc<TimingSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let query = self.search_input.read(cx).value().to_string();
        let filtered_indices = self.filtered_path_indices(timing, &query);
        let selected_idx_in_timing = self
            .selected_path_index
            .and_then(|idx| {
                filtered_indices
                    .iter()
                    .copied()
                    .find(|&i| timing.paths.get(i).is_some_and(|p| p.index == idx))
            })
            .or_else(|| filtered_indices.first().copied());
        let selected_path_number = selected_idx_in_timing
            .and_then(|i| timing.paths.get(i))
            .map(|p| p.index);

        let panel_for_filter = cx.weak_entity();
        let check_filter_slider = multi_slider_compact(
            "timing-filter-check-slider",
            vec![
                MultiSliderOption {
                    value: CheckFilter::All,
                    label: "All".into(),
                    tooltip: Some("Show all timing check types".into()),
                    id: ElementId::Name("timing-filter-all".into()),
                },
                MultiSliderOption {
                    value: CheckFilter::Setup,
                    label: "Setup".into(),
                    tooltip: Some("Show setup / max-delay timing paths".into()),
                    id: ElementId::Name("timing-filter-setup".into()),
                },
                MultiSliderOption {
                    value: CheckFilter::Hold,
                    label: "Hold".into(),
                    tooltip: Some("Show hold / min-delay timing paths".into()),
                    id: ElementId::Name("timing-filter-hold".into()),
                },
                MultiSliderOption {
                    value: CheckFilter::PulseWidth,
                    label: "Pulse Width".into(),
                    tooltip: Some("Show minimum pulse width / clock period checks".into()),
                    id: ElementId::Name("timing-filter-pulse-width".into()),
                },
            ],
            self.check_filter,
            window,
            cx,
            move |filter, _window, cx| {
                let _ = panel_for_filter.update(cx, |this, cx| {
                    if this.check_filter != filter {
                        this.check_filter = filter;
                        this.paths_list_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                        this.sync_editor_highlight_current(cx);
                        cx.notify();
                    }
                });
            },
        );

        let panel_for_sort = cx.weak_entity();
        let sort_slider = multi_slider_compact(
            "timing-sort-slider",
            vec![
                MultiSliderOption {
                    value: PathSort::Slack,
                    label: "Slack".into(),
                    tooltip: Some("Sort by worst slack first".into()),
                    id: ElementId::Name("timing-sort-slack".into()),
                },
                MultiSliderOption {
                    value: PathSort::Delay,
                    label: "Delay".into(),
                    tooltip: Some("Sort by largest total path delay first".into()),
                    id: ElementId::Name("timing-sort-delay".into()),
                },
                MultiSliderOption {
                    value: PathSort::Levels,
                    label: "Levels".into(),
                    tooltip: Some("Sort by deepest logic levels first".into()),
                    id: ElementId::Name("timing-sort-levels".into()),
                },
                MultiSliderOption {
                    value: PathSort::RoutePct,
                    label: "Route %".into(),
                    tooltip: Some("Sort by highest routing-delay share first".into()),
                    id: ElementId::Name("timing-sort-route".into()),
                },
            ],
            self.sort_by,
            window,
            cx,
            move |sort, _window, cx| {
                let _ = panel_for_sort.update(cx, |this, cx| {
                    if this.sort_by != sort {
                        this.sort_by = sort;
                        this.paths_list_scroll
                            .scroll_to_item(0, ScrollStrategy::Top);
                        this.sync_editor_highlight_current(cx);
                        cx.notify();
                    }
                });
            },
        );

        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;

        let filter_bar_content = div()
            .flex_none()
            .min_w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .child(
                div()
                    .w(px(200.))
                    .flex_none()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.ignore_next_panel_focus = true;
                        }),
                    )
                    .child(Input::new(&self.search_input).small().cleanable(true)),
            )
            .child(div().flex_none().child(check_filter_slider))
            .child(
                div().flex_none().child(
                    toggle_button("timing-filter-failing", "Failing Only", self.failing_only)
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.failing_only = !this.failing_only;
                            this.paths_list_scroll
                                .scroll_to_item(0, ScrollStrategy::Top);
                            this.sync_editor_highlight_current(cx);
                            cx.notify();
                        })),
                ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .ml_auto()
                    .whitespace_nowrap()
                    .child(div().text_xs().text_color(muted_fg).child("Sort:"))
                    .child(sort_slider),
            );
        let filter_bar = horizontal_toolbar_bar(
            "timing-paths-filter-scroll",
            &self.paths_filter_scroll,
            theme.background,
            border,
            filter_bar_content,
        );

        let row_count = filtered_indices.len();
        let list_pane = if row_count == 0 {
            div()
                .id("timing-paths-list-region")
                .w(px(340.))
                .max_w(relative(0.42))
                .min_w(px(180.))
                .flex_shrink_0()
                .border_r_1()
                .border_color(border)
                .min_h_0()
                .overflow_hidden()
                .p_4()
                .text_xs()
                .text_color(muted_fg)
                .child("No timing paths match the current filters.")
                .into_any_element()
        } else {
            let timing_for_list = timing.clone();
            let indices_for_list = filtered_indices.clone();
            let list = uniform_list(
                "timing-paths-list",
                row_count,
                cx.processor(move |_this, range: Range<usize>, _window, cx| {
                    let theme = cx.theme();
                    let border = theme.border;
                    let muted_fg = theme.muted_foreground;
                    let fg = theme.foreground;
                    let bg = theme.background;
                    let hover_bg = theme.muted;
                    let active_bg = theme.accent;
                    let primary = theme.primary;
                    let mono = theme.mono_font_family.clone();

                    let mut items = Vec::with_capacity(range.len());
                    for row_ix in range {
                        let Some(&path_slot) = indices_for_list.get(row_ix) else {
                            continue;
                        };
                        let Some(path) = timing_for_list.paths.get(path_slot) else {
                            continue;
                        };
                        let p_idx = path.index;
                        let is_selected = selected_path_number == Some(p_idx);
                        let s_color = slack_color(path.slack_ns, theme);
                        let src_is_translated = path.translated_source().is_some();
                        let dst_is_translated = path.translated_destination().is_some();
                        let src_label = path.display_source();
                        let dst_label = path.display_destination();
                        let full_route = format!("{src_label} → {dst_label}");
                        let (display_src, display_dst) =
                            condense_path_pair_parts(src_label, dst_label, " → ", 40);
                        let display_route_condensed =
                            display_src != src_label || display_dst != dst_label;
                        let has_raw_diff = (src_is_translated
                            && !path.source.is_empty()
                            && src_label != path.source)
                            || (dst_is_translated
                                && !path.destination.is_empty()
                                && dst_label != path.destination);
                        let route_tooltip = if has_raw_diff {
                            let raw_src = if path.source.is_empty() {
                                src_label
                            } else {
                                path.source.as_str()
                            };
                            let raw_dst = if path.destination.is_empty() {
                                dst_label
                            } else {
                                path.destination.as_str()
                            };
                            Some(format!("{full_route}\nRaw: {raw_src} → {raw_dst}"))
                        } else if display_route_condensed {
                            Some(full_route)
                        } else {
                            None
                        };
                        let meta = format!(
                            "{} · {} levels · route {}",
                            path.check_type.label(),
                            path.logic_levels
                                .map(|l| l.to_string())
                                .unwrap_or_else(|| "—".to_owned()),
                            path.route_percent()
                                .map(|r| format!("{r:.0}%"))
                                .unwrap_or_else(|| "—".to_owned()),
                        );

                        items.push(
                            div().w_full().px_2().pb_1().child(
                                div()
                                    .id(("timing-path-row", p_idx))
                                    .test_support()
                                    .px_2()
                                    .py_1p5()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(if is_selected { primary } else { border })
                                    .bg(if is_selected { active_bg } else { bg })
                                    .cursor_pointer()
                                    .when(!is_selected, |el| el.hover(move |el| el.bg(hover_bg)))
                                    .when_some(route_tooltip, |el, tip| {
                                        el.tooltip(move |window, cx| {
                                            Tooltip::new(tip.clone()).build(window, cx)
                                        })
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.select_path(p_idx, cx);
                                    }))
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .font_family(mono.clone())
                                                    .text_color(s_color)
                                                    .whitespace_nowrap()
                                                    .child(format!(
                                                        "#{p_idx} · {}",
                                                        fmt_slack(path.slack_ns)
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_xs()
                                                    .text_color(muted_fg)
                                                    .whitespace_nowrap()
                                                    .child(meta),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .overflow_hidden()
                                            .text_xs()
                                            .font_family(mono.clone())
                                            .whitespace_nowrap()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(if src_is_translated {
                                                        fg
                                                    } else {
                                                        muted_fg
                                                    })
                                                    .child(display_src),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .text_color(muted_fg)
                                                    .child(" → "),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .text_color(if dst_is_translated {
                                                        fg
                                                    } else {
                                                        muted_fg
                                                    })
                                                    .child(display_dst),
                                            ),
                                    ),
                            ),
                        );
                    }
                    items
                }),
            )
            .size_full()
            .pt_2()
            .smooth_scroll_uniform_list(&self.paths_list_scroll);

            div()
                .id("timing-paths-list-region")
                .w(px(340.))
                .max_w(relative(0.42))
                .min_w(px(180.))
                .flex_shrink_0()
                .border_r_1()
                .border_color(border)
                .min_h_0()
                .relative()
                .overflow_hidden()
                .child(list)
                .vertical_scrollbar(self.paths_list_scroll.scroll_handle())
                .into_any_element()
        };

        let detail_pane =
            if let Some(path) = selected_idx_in_timing.and_then(|i| timing.paths.get(i)) {
                self.render_path_inspector(path, cx)
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_xs()
                    .text_color(muted_fg)
                    .child("Select a timing path to inspect its breakdown.")
                    .into_any_element()
            };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(filter_bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .child(list_pane)
                    .child(detail_pane),
            )
            .into_any_element()
    }

    fn render_path_inspector(&mut self, path: &TimingPath, cx: &mut Context<Self>) -> AnyElement {
        let (live_constraints, live_top_ports) = self.live_constraints_and_ports();
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let fg = theme.foreground;
        let mono = theme.mono_font_family.clone();
        let hover_bg = theme.muted;

        let src_loc = path.source_lucid.clone();
        let dst_loc = path.destination_lucid.clone();
        let src_is_translated = path.translated_source().is_some();
        let src_translated = path
            .translated_source()
            .filter(|t| !path.source.is_empty() && *t != path.source)
            .map(str::to_owned);
        let src_raw = if !path.source.is_empty() {
            path.source.clone()
        } else {
            path.display_source().to_owned()
        };
        let dst_is_translated = path.translated_destination().is_some();
        let dst_translated = path
            .translated_destination()
            .filter(|t| !path.destination.is_empty() && *t != path.destination)
            .map(str::to_owned);
        let dst_raw = if !path.destination.is_empty() {
            path.destination.clone()
        } else {
            path.display_destination().to_owned()
        };

        // Waterfall delay bar
        let ratio_split = match (path.logic_percent(), path.route_percent()) {
            (Some(l), Some(r)) => {
                let l_clamped = l.clamp(0.0, 100.0);
                let r_clamped = r.clamp(0.0, (100.0 - l_clamped).max(0.0));
                Some((l_clamped, r_clamped))
            }
            (Some(l), None) => {
                let l_clamped = l.clamp(0.0, 100.0);
                Some((l_clamped, (100.0 - l_clamped).max(0.0)))
            }
            (None, Some(r)) => {
                let r_clamped = r.clamp(0.0, 100.0);
                Some(((100.0 - r_clamped).max(0.0), r_clamped))
            }
            (None, None) => None,
        };
        let split_label = match ratio_split {
            Some((logic_pct, route_pct)) => format!(
                "Logic: {} ({logic_pct:.0}%) · Route: {} ({route_pct:.0}%)",
                fmt_ns(path.logic_delay_ns),
                fmt_ns(path.route_delay_ns),
            ),
            None => format!(
                "Logic: {} · Route: {}",
                fmt_ns(path.logic_delay_ns),
                fmt_ns(path.route_delay_ns),
            ),
        };
        let path_id = path.index;
        let delay_bar = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_x_3()
                    .gap_y_0p5()
                    .text_xs()
                    .text_color(muted_fg)
                    .cursor_text()
                    .child(div().min_w_0().child(SelectableText::new(
                        ("timing-path-split", path_id),
                        split_label,
                    )))
                    .child(div().min_w_0().child(SelectableText::new(
                        ("timing-path-req", path_id),
                        format!(
                            "Data Path: {} · Req: {}",
                            fmt_ns(path.data_path_delay_ns),
                            fmt_ns(path.requirement_ns)
                        ),
                    ))),
            )
            .child(
                div()
                    .w_full()
                    .h(px(10.))
                    .rounded_sm()
                    .overflow_hidden()
                    .bg(muted)
                    .flex()
                    .when_some(ratio_split, |bar, (logic_pct, route_pct)| {
                        bar.child(
                            div()
                                .h_full()
                                .w(relative((logic_pct / 100.0) as f32))
                                .bg(theme.primary),
                        )
                        .child(
                            div()
                                .h_full()
                                .w(relative((route_pct / 100.0) as f32))
                                .bg(theme.warning),
                        )
                    }),
            );

        let known_acf_clocks: BTreeSet<String> = live_constraints
            .as_ref()
            .as_ref()
            .map(|set| {
                set.pins
                    .iter()
                    .filter(|p| p.attributes.frequency_hz.is_some())
                    .map(|p| p.port.to_string())
                    .collect()
            })
            .unwrap_or_default();
        let cdc_clock_pair = match (path.launch_clock.as_deref(), path.capture_clock.as_deref()) {
            (Some(launch), Some(capture)) => {
                let a = normalize_clock_name(launch, &known_acf_clocks);
                let b = normalize_clock_name(capture, &known_acf_clocks);
                (!a.is_empty() && !b.is_empty() && a != b).then_some((a, b))
            }
            _ => None,
        };
        let untimed_target = path
            .is_failing()
            .then(|| {
                untimed_port_quickfix_target(
                    &path.source,
                    &path.destination,
                    live_top_ports.as_ref().as_ref(),
                    live_constraints.as_ref().as_ref(),
                )
            })
            .flatten();

        let diagnoses = (!path.diagnoses.is_empty()).then(|| {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(path.diagnoses.iter().enumerate().map(|(diag_idx, d)| {
                    let show_async_fix =
                        d.kind == TimingDiagnosisKind::CrossClockDomain && cdc_clock_pair.is_some();
                    let async_pair = show_async_fix.then(|| cdc_clock_pair.clone()).flatten();
                    div()
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p_2p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.warning.alpha(0.5))
                        .bg(theme.warning.alpha(0.08))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.warning)
                                        .cursor_text()
                                        .child(SelectableText::new(
                                            SharedString::from(format!(
                                                "timing-p{path_id}-diag-badge-{diag_idx}"
                                            )),
                                            d.badge.clone(),
                                        )),
                                )
                                .when_some(async_pair, |row, (clk_a, clk_b)| {
                                    let btn_id = if diag_idx == 0 {
                                        SharedString::from("timing-quickfix-mark-async")
                                    } else {
                                        SharedString::from(format!(
                                            "timing-quickfix-mark-async-{diag_idx}"
                                        ))
                                    };
                                    row.child(
                                        div().flex_shrink_0().child(
                                            Button::new(btn_id)
                                                .xsmall()
                                                .outline()
                                                .label(format!("Mark {clk_a} ↔ {clk_b} Async"))
                                                .tooltip(
                                                    "Add `clock_group async` for these two clocks in your project ACF file",
                                                )
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.toggle_clock_pair_async(
                                                        clk_a.clone(),
                                                        clk_b.clone(),
                                                        true,
                                                        window,
                                                        cx,
                                                    );
                                                })),
                                        ),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(theme.foreground)
                                .cursor_text()
                                .child(SelectableText::new(
                                    SharedString::from(format!(
                                        "timing-p{path_id}-diag-msg-{diag_idx}"
                                    )),
                                    d.message.clone(),
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted_fg)
                                .cursor_text()
                                .child(SelectableText::new(
                                    SharedString::from(format!(
                                        "timing-p{path_id}-diag-sug-{diag_idx}"
                                    )),
                                    format!("Suggestion: {}", d.suggestion),
                                )),
                        )
                }))
        });

        let untimed_quickfix = untimed_target.map(|(port_name, direction)| {
            let port_for_click = port_name.clone();
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .p_2()
                .rounded_sm()
                .border_1()
                .border_color(border)
                .bg(muted)
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(180.))
                        .text_xs()
                        .text_color(muted_fg)
                        .cursor_text()
                        .child(SelectableText::new(
                            ("timing-untimed-msg", path_id),
                            format!(
                                "External I/O path involves top-level port `{port_name}`. If this pin is asynchronous (button, LED, reset, slow control), mark it untimed."
                            ),
                        )),
                )
                .child(
                    div().flex_shrink_0().child(
                        Button::new("timing-quickfix-mark-untimed")
                            .xsmall()
                            .outline()
                            .label(format!("Mark `{port_name}` Untimed"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.mark_port_untimed(port_for_click.clone(), direction, window, cx);
                            })),
                    ),
                )
        });

        let hops_table = if path.hops.is_empty() {
            div()
                .w_full()
                .min_w_0()
                .text_xs()
                .text_color(muted_fg)
                .child("No per-hop delay breakdown available for this path.")
        } else {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .child(format!("Data Path Breakdown ({} hops)", path.hops.len())),
                )
                .child(horizontal_scroll_table(
                    "timing-hops-table-scroll",
                    &self.hops_table_scroll,
                    px(520.),
                    border,
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .bg(muted)
                                .border_b_1()
                                .border_color(border)
                                .text_xs()
                                .font_semibold()
                                .text_color(muted_fg)
                                .child(
                                    div()
                                        .w(px(32.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("#"),
                                )
                                .child(
                                    div()
                                        .w(px(58.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Kind"),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(220.))
                                        .whitespace_nowrap()
                                        .child("Signal / Cell"),
                                )
                                .child(
                                    div()
                                        .w(px(52.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Fanout"),
                                )
                                .child(
                                    div()
                                        .w(px(72.))
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .child("Delay"),
                                ),
                        )
                        .children(path.hops.iter().enumerate().map(|(i, hop)| {
                            let hop_loc = hop.lucid.clone();
                            let kind_label = match hop.kind {
                                TimingHopKind::Logic => "Logic",
                                TimingHopKind::Route => "Route",
                                TimingHopKind::Clock => "Clock",
                                TimingHopKind::Unknown => "—",
                            };
                            let kind_color = match hop.kind {
                                TimingHopKind::Logic => theme.primary,
                                TimingHopKind::Route => theme.warning,
                                TimingHopKind::Clock => theme.info,
                                TimingHopKind::Unknown => muted_fg,
                            };
                            let raw_label = hop.raw_label().to_owned();
                            let hop_is_translated = hop.translated_name().is_some();
                            let translated_label = hop
                                .translated_name()
                                .filter(|t| *t != raw_label)
                                .map(str::to_owned);
                            let hop_tooltip = match &translated_label {
                                Some(translated) => Some(format!("{translated}\nRaw: {raw_label}")),
                                None => (raw_label.chars().count() > 45).then(|| raw_label.clone()),
                            };
                            let clickable = hop_loc.is_some();
                            let mut row = div()
                                .id(("timing-hop-row", i))
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .px_2()
                                .py_1()
                                .border_t_1()
                                .border_color(border.alpha(0.5))
                                .text_xs()
                                .font_family(mono.clone());
                            if let Some(tip) = hop_tooltip {
                                row = row.tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                });
                            }
                            if let Some(loc) = hop_loc {
                                row = row
                                    .cursor_pointer()
                                    .hover(move |r| r.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if !TextSelection::selected_text(window, cx).is_empty() {
                                            return;
                                        }
                                        this.jump_to_lucid_location(&loc, window, cx);
                                    }));
                            } else {
                                row = row.cursor_text();
                            }
                            let name_color = if clickable { theme.primary } else { fg };
                            let signal_cell = if let Some(translated) = translated_label {
                                div()
                                    .flex_1()
                                    .min_w(px(220.))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_color(name_color)
                                            .child(SelectableText::new(
                                                SharedString::from(format!(
                                                    "timing-p{path_id}-hop-trans-{i}"
                                                )),
                                                translated,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_color(muted_fg)
                                            .child(SelectableText::new(
                                                SharedString::from(format!(
                                                    "timing-p{path_id}-hop-raw-{i}"
                                                )),
                                                raw_label,
                                            )),
                                    )
                            } else {
                                div()
                                    .flex_1()
                                    .min_w(px(220.))
                                    .text_color(if hop_is_translated {
                                        name_color
                                    } else {
                                        muted_fg
                                    })
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(SelectableText::new(
                                        SharedString::from(format!(
                                            "timing-p{path_id}-hop-raw-{i}"
                                        )),
                                        raw_label,
                                    ))
                            };
                            row.child(
                                div()
                                    .w(px(32.))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(muted_fg)
                                    .child(SelectableText::new(
                                        SharedString::from(format!(
                                            "timing-p{path_id}-hop-idx-{i}"
                                        )),
                                        (i + 1).to_string(),
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(58.))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(kind_color)
                                    .child(SelectableText::new(
                                        SharedString::from(format!(
                                            "timing-p{path_id}-hop-kind-{i}"
                                        )),
                                        kind_label,
                                    )),
                            )
                            .child(signal_cell)
                            .child(
                                div()
                                    .w(px(52.))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(muted_fg)
                                    .child(SelectableText::new(
                                        SharedString::from(format!(
                                            "timing-p{path_id}-hop-fanout-{i}"
                                        )),
                                        hop.fanout
                                            .map(|f| f.to_string())
                                            .unwrap_or_else(|| "—".to_owned()),
                                    )),
                            )
                            .child(
                                div()
                                    .w(px(72.))
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_color(fg)
                                    .child(SelectableText::new(
                                        SharedString::from(format!(
                                            "timing-p{path_id}-hop-delay-{i}"
                                        )),
                                        fmt_ns(hop.incr_delay_ns),
                                    )),
                            )
                        })),
                ))
        };

        let from_content = if let Some(translated) = src_translated {
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .whitespace_nowrap()
                .font_family(mono.clone())
                .cursor_text()
                .child(div().text_color(fg).child(SelectableText::new(
                    ("timing-path-from-trans", path_id),
                    translated,
                )))
                .child(div().text_color(muted_fg).child(SelectableText::new(
                    ("timing-path-from-raw", path_id),
                    src_raw,
                )))
        } else {
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .font_family(mono.clone())
                .text_color(if src_is_translated { fg } else { muted_fg })
                .cursor_text()
                .child(SelectableText::new(
                    ("timing-path-from-raw", path_id),
                    src_raw,
                ))
        };

        let from_scroll_box = div()
            .flex_1()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("timing-path-from-scroll")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .pb_1()
                    .child(from_content)
                    .smooth_scroll(&self.path_from_scroll),
            )
            .horizontal_scrollbar(self.path_from_scroll.scroll_handle());

        let to_content = if let Some(translated) = dst_translated {
            div()
                .flex()
                .items_center()
                .gap_2()
                .flex_shrink_0()
                .whitespace_nowrap()
                .font_family(mono.clone())
                .cursor_text()
                .child(div().text_color(fg).child(SelectableText::new(
                    ("timing-path-to-trans", path_id),
                    translated,
                )))
                .child(div().text_color(muted_fg).child(SelectableText::new(
                    ("timing-path-to-raw", path_id),
                    dst_raw,
                )))
        } else {
            div()
                .flex_shrink_0()
                .whitespace_nowrap()
                .font_family(mono.clone())
                .text_color(if dst_is_translated { fg } else { muted_fg })
                .cursor_text()
                .child(SelectableText::new(
                    ("timing-path-to-raw", path_id),
                    dst_raw,
                ))
        };

        let to_scroll_box = div()
            .flex_1()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("timing-path-to-scroll")
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .pb_1()
                    .child(to_content)
                    .smooth_scroll(&self.path_to_scroll),
            )
            .horizontal_scrollbar(self.path_to_scroll.scroll_handle());

        smooth_vertical_scroll_region(
            "timing-path-detail-region",
            "timing-path-detail",
            &self.path_detail_scroll,
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_x_3()
                        .gap_y_1()
                        .cursor_text()
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_sm()
                                .font_semibold()
                                .text_color(slack_color(path.slack_ns, theme))
                                .child(SelectableText::new(
                                    ("timing-path-title", path_id),
                                    format!(
                                        "Path #{} · {} · Slack {}",
                                        path.index,
                                        path.check_type.label(),
                                        fmt_slack(path.slack_ns)
                                    ),
                                )),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted_fg)
                                .child(SelectableText::new(
                                    ("timing-path-clocks", path_id),
                                    format!(
                                        "{} → {}",
                                        path.launch_clock.as_deref().unwrap_or("—"),
                                        path.capture_clock.as_deref().unwrap_or("—"),
                                    ),
                                )),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .bg(muted)
                        .overflow_hidden()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .w(px(38.))
                                        .flex_shrink_0()
                                        .font_family(mono.clone())
                                        .text_color(muted_fg)
                                        .child("From:"),
                                )
                                .child(from_scroll_box)
                                .when_some(src_loc, |row, loc| {
                                    row.child(
                                        div().flex_shrink_0().child(
                                            Button::new("timing-jump-source")
                                                .xsmall()
                                                .outline()
                                                .label("Jump to Source")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.jump_to_lucid_location(
                                                            &loc, window, cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .w(px(38.))
                                        .flex_shrink_0()
                                        .font_family(mono.clone())
                                        .text_color(muted_fg)
                                        .child("To:"),
                                )
                                .child(to_scroll_box)
                                .when_some(dst_loc, |row, loc| {
                                    row.child(
                                        div().flex_shrink_0().child(
                                            Button::new("timing-jump-dest")
                                                .xsmall()
                                                .outline()
                                                .label("Jump to Dest")
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.jump_to_lucid_location(
                                                            &loc, window, cx,
                                                        );
                                                    },
                                                )),
                                        ),
                                    )
                                }),
                        ),
                )
                .child(delay_bar)
                .children(diagnoses)
                .children(untimed_quickfix)
                .child(hops_table),
        )
        .flex_1()
        .min_w_0()
        .min_h_0()
        .into_any_element()
    }

    fn render_hotspots(&self, timing: &TimingSummary, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        smooth_vertical_scroll_region(
            "timing-hotspots-scroll-region",
            "timing-hotspots-scroll",
            &self.main_scroll,
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child("Module & Instance Timing Hotspots"),
                )
                .when(timing.module_hotspots.is_empty(), |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("No module-level hotspots resolved for this build."),
                    )
                })
                .children(timing.module_hotspots.iter().enumerate().map(|(i, hs)| {
                    let s_color = slack_color(hs.worst_slack_ns, theme);
                    let module_query = hs.instance_path.clone();
                    let hotspot_check_filter = if timing.paths.iter().any(|p| {
                        p.is_failing()
                            && !matches!(
                                p.check_type,
                                TimingCheckType::Setup | TimingCheckType::Recovery
                            )
                            && path_hotspot_key(p) == hs.instance_path
                    }) {
                        CheckFilter::All
                    } else {
                        CheckFilter::Setup
                    };
                    let lucid_file = hs.file.clone();
                    let full_title = if hs.instance_path == hs.module_name {
                        hs.instance_path.clone()
                    } else {
                        format!("{} ({})", hs.instance_path, hs.module_name)
                    };
                    let display_title = condense_middle(&full_title, 64);
                    let title_tooltip = (display_title != full_title
                        || full_title.chars().count() > 36)
                        .then_some(full_title);
                    div()
                        .id(("timing-hotspot-row", i))
                        .w_full()
                        .min_w_0()
                        .overflow_hidden()
                        .p_3()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .bg(muted)
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_x_3()
                        .gap_y_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(160.))
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .id(("timing-hotspot-title", i))
                                        .w_full()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(mono.clone())
                                        .cursor_text()
                                        .when_some(title_tooltip, |el, tip| {
                                            el.tooltip(move |window, cx| {
                                                Tooltip::new(tip.clone()).build(window, cx)
                                            })
                                        })
                                        .child(SelectableText::new(
                                            ("timing-hs-title-txt", i),
                                            display_title,
                                        )),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(muted_fg)
                                        .cursor_text()
                                        .child(SelectableText::new(
                                            ("timing-hs-meta-txt", i),
                                            format!(
                                                "{} failing / {} total paths · Worst slack: {}",
                                                hs.failing_paths,
                                                hs.total_paths,
                                                fmt_slack(hs.worst_slack_ns)
                                            ),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .ml_auto()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .whitespace_nowrap()
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(mono.clone())
                                        .text_color(s_color)
                                        .cursor_text()
                                        .child(SelectableText::new(
                                            ("timing-hs-slack-txt", i),
                                            fmt_slack(hs.worst_slack_ns),
                                        )),
                                )
                                .child(
                                    Button::new(("timing-hotspot-filter", i))
                                        .xsmall()
                                        .outline()
                                        .label("Filter Paths")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.clock_filter = None;
                                            this.check_filter = hotspot_check_filter;
                                            this.failing_only = false;
                                            this.selected_path_index = None;
                                            this.search_input.update(cx, |input, cx| {
                                                input.set_value(module_query.clone(), window, cx);
                                            });
                                            this.active_tab = TimingTab::Paths;
                                            this.paths_list_scroll
                                                .scroll_to_item(0, ScrollStrategy::Top);
                                            this.sync_editor_highlight_current(cx);
                                            cx.notify();
                                        })),
                                )
                                .when_some(lucid_file.filter(|f| !f.is_empty()), |row, file| {
                                    row.child(
                                        Button::new(("timing-hotspot-open", i))
                                            .xsmall()
                                            .outline()
                                            .label("Open File")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.jump_to_lucid_file(&file, window, cx);
                                            })),
                                    )
                                }),
                        )
                })),
        )
        .flex_1()
        .min_w_0()
        .min_h_0()
        .into_any_element()
    }

    fn render_history(&self, entries: &[TimingHistoryEntry], cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let baseline_idx = self
            .baseline_history_index
            .filter(|&idx| idx < entries.len())
            .or_else(|| (entries.len() >= 2).then(|| entries.len() - 2));
        let baseline = baseline_idx.and_then(|idx| entries.get(idx));

        smooth_vertical_scroll_region(
            "timing-history-scroll-region",
            "timing-history-scroll",
            &self.main_scroll,
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child("Build Timing History & Compare"),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("Click any run to use it as the comparison baseline."),
                        ),
                )
                .when(entries.is_empty(), |col| {
                    col.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("No recorded build history yet. Run a build to start tracking timing trends."),
                    )
                })
                .when(!entries.is_empty(), |col| {
                    col.child(horizontal_scroll_table(
                        "timing-history-table-scroll",
                        &self.history_table_scroll,
                        px(720.),
                        border,
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_3()
                                    .py_1p5()
                                    .bg(muted)
                                    .border_b_1()
                                    .border_color(border)
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted_fg)
                                    .child(
                                        div()
                                            .w(px(55.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child("Run"),
                                    )
                                    .child(
                                        div()
                                            .w(px(110.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child("Toolchain"),
                                    )
                                    .child(
                                        div()
                                            .w(px(95.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child("Status"),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child("WNS"),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child("Δ WNS"),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child("Fmax"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(120.))
                                            .whitespace_nowrap()
                                            .child("Strategy"),
                                    ),
                            )
                            .children(entries.iter().enumerate().rev().map(|(idx, entry)| {
                                let is_baseline = baseline_idx == Some(idx);
                                let delta_wns = match (entry.wns_ns, baseline.and_then(|b| b.wns_ns)) {
                                    (Some(cur), Some(base)) if !is_baseline => Some(cur - base),
                                    _ => None,
                                };
                                let delta_color = match delta_wns {
                                    Some(d) if d > 0.0005 => theme.success,
                                    Some(d) if d < -0.0005 => theme.danger,
                                    _ => muted_fg,
                                };
                                let status_color = match entry.status {
                                    TimingStatus::Failed => theme.danger,
                                    TimingStatus::MetWithWarning => theme.warning,
                                    TimingStatus::Met => theme.success,
                                    TimingStatus::Unknown => muted_fg,
                                };
                                div()
                                    .id(("timing-history-row", idx))
                                    .w_full()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_3()
                                    .py_1p5()
                                    .border_t_1()
                                    .border_color(border.alpha(0.5))
                                    .bg(if is_baseline {
                                        theme.accent
                                    } else {
                                        theme.background
                                    })
                                    .cursor_pointer()
                                    .hover(move |r| r.bg(muted))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if !TextSelection::selected_text(window, cx).is_empty() {
                                            return;
                                        }
                                        this.baseline_history_index = Some(idx);
                                        cx.notify();
                                    }))
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .child(
                                        div()
                                            .w(px(55.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child(SelectableText::new(
                                                ("timing-hist-run-txt", idx),
                                                if is_baseline {
                                                    format!("#{} *", idx + 1)
                                                } else {
                                                    format!("#{}", idx + 1)
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .w(px(110.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_color(muted_fg)
                                            .child(SelectableText::new(
                                                ("timing-hist-tool-txt", idx),
                                                entry.toolchain.label(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .w(px(95.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_color(status_color)
                                            .child(SelectableText::new(
                                                ("timing-hist-status-txt", idx),
                                                entry.status.label(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_color(slack_color(entry.wns_ns, theme))
                                            .child(SelectableText::new(
                                                ("timing-hist-wns-txt", idx),
                                                fmt_slack(entry.wns_ns),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .text_color(delta_color)
                                            .child(SelectableText::new(
                                                ("timing-hist-delta-txt", idx),
                                                if is_baseline {
                                                    "baseline".to_owned()
                                                } else {
                                                    delta_wns
                                                        .map(|d| format!("{d:+.3} ns"))
                                                        .unwrap_or_else(|| "—".to_owned())
                                                },
                                            )),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .flex_shrink_0()
                                            .whitespace_nowrap()
                                            .child(SelectableText::new(
                                                ("timing-hist-fmax-txt", idx),
                                                entry
                                                    .fmax_mhz
                                                    .map(|f| format!("{f:.1} MHz"))
                                                    .unwrap_or_else(|| "—".to_owned()),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(120.))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_color(muted_fg)
                                            .child(SelectableText::new(
                                                ("timing-hist-strat-txt", idx),
                                                entry.strategy.clone(),
                                            )),
                                    )
                            })),
                    ))
                }),
        )
        .flex_1()
        .min_w_0()
        .min_h_0()
        .into_any_element()
    }
}

impl Render for TimingPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let timing = self.current_timing();
        if self.highlight_in_editor {
            self.sync_editor_highlight(timing.as_ref(), cx);
        }
        let history_entries = self.refresh_history_entries();
        let history_count = history_entries.len();

        let body = match timing.as_ref() {
            Some(summary) => match self.active_tab {
                TimingTab::Overview => self.render_overview(summary, window, cx),
                TimingTab::Paths => self.render_paths(summary, window, cx),
                TimingTab::Hotspots => self.render_hotspots(summary, cx),
                TimingTab::History => self.render_history(&history_entries, cx),
            },
            None => {
                if self.active_tab == TimingTab::History {
                    self.render_history(&history_entries, cx)
                } else {
                    let shell_build = self.shell.clone();
                    let (all_pairs, relevant_pairs) = self.cached_clock_pairs(None);
                    let relationships_section =
                        self.render_clock_relationships(&all_pairs, &relevant_pairs, window, cx);
                    smooth_vertical_scroll_region(
                        "timing-empty-scroll-region",
                        "timing-empty-scroll",
                        &self.main_scroll,
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .gap_3()
                            .p_6()
                            .child(
                                div()
                                    .max_w_full()
                                    .text_sm()
                                    .font_semibold()
                                    .child("No Timing Report Available"),
                            )
                            .child(
                                div()
                                    .max_w_full()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child("Build the project to inspect clocks, critical paths, and module hotspots."),
                            )
                            .child(
                                Button::new("timing-empty-build")
                                    .primary()
                                    .small()
                                    .label("Build Project")
                                    .on_click(move |_, window, cx| {
                                        let shell = shell_build.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = shell.update(cx, |shell, cx| {
                                                shell.start_build(window, cx);
                                            });
                                        });
                                    }),
                            )
                            .when_some(relationships_section, |container, rel| {
                                container.child(
                                    div().w_full().min_w_0().max_w(px(640.)).pt_4().child(rel),
                                )
                            }),
                    )
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .into_any_element()
                }
            }
        };

        let header = self.render_header(timing.as_deref(), cx);
        let tab_bar = self.render_tab_bar(timing.as_deref(), history_count, window, cx);

        div()
            .id("timing-analyzer-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if std::mem::take(&mut this.ignore_next_panel_focus) {
                        return;
                    }
                    if !this.focus_handle.is_focused(window) {
                        this.focus_handle.focus(window, cx);
                    }
                }),
            )
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .child(header)
            .child(tab_bar)
            .children(self.status_notice.clone().map(|notice| {
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .px_4()
                    .py_1()
                    .bg(muted)
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted_fg)
                    .cursor_text()
                    .child(SelectableText::new("timing-status-notice-txt", notice))
            }))
            .child(body)
            .contain_text_selection("timing-analyzer-selection")
    }
}

fn horizontal_toolbar_bar(
    scroll_id: &'static str,
    scroll_handle: &SmoothScrollHandle,
    bg: Hsla,
    border: Hsla,
    content: impl IntoElement,
) -> AnyElement {
    div()
        .relative()
        .w_full()
        .min_w_0()
        .flex_none()
        .flex()
        .flex_row()
        .overflow_hidden()
        .bg(bg)
        .border_b_1()
        .border_color(border)
        .child(
            div()
                .id(scroll_id)
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(content)
                .smooth_scroll(scroll_handle)
                .map_vertical_wheel_to_horizontal(),
        )
        .horizontal_scrollbar(scroll_handle.scroll_handle())
        .into_any_element()
}

fn horizontal_scroll_table(
    scroll_id: &'static str,
    scroll_handle: &SmoothScrollHandle,
    min_width: Pixels,
    border: Hsla,
    content: impl IntoElement,
) -> Div {
    div()
        .relative()
        .w_full()
        .min_w_0()
        .rounded_sm()
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .child(
            div()
                .id(scroll_id)
                .w_full()
                .min_w_0()
                .flex()
                .flex_row()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .child(
                    div()
                        .flex_none()
                        .min_w(min_width)
                        .w_full()
                        .flex()
                        .flex_col()
                        .child(content),
                )
                .smooth_scroll(scroll_handle),
        )
        .horizontal_scrollbar(scroll_handle.scroll_handle())
}

fn fmt_slack(slack: Option<f64>) -> String {
    slack
        .map(|s| format!("{s:+.3} ns"))
        .unwrap_or_else(|| "—".to_owned())
}

fn fmt_ns(value: Option<f64>) -> String {
    value
        .map(|v| format!("{v:.3} ns"))
        .unwrap_or_else(|| "—".to_owned())
}

fn slack_color(slack: Option<f64>, theme: &gpui_kit::component::Theme) -> Hsla {
    match slack {
        Some(s) if s < 0.0 => theme.danger,
        Some(s) if s < 0.25 => theme.warning,
        Some(_) => theme.success,
        None => theme.muted_foreground,
    }
}

/// Condenses a long hierarchical path by collapsing the middle with `…`, keeping
/// both the beginning and end intact (slightly favoring the tail so leaf signal
/// or register names remain readable).
fn condense_middle(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let avail = max_chars - 1;
    let mut head_len = (avail * 2) / 5;
    if avail >= 2 && head_len == 0 {
        head_len = 1;
    }
    let tail_len = avail - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(char_count - tail_len).collect();
    format!("{head}…{tail}")
}

/// Condenses `(src, dst)` to fit `src<sep>dst` within `max_total_chars`, sharing unused
/// budget from a short endpoint with the longer endpoint before condensing either middle.
fn condense_path_pair_parts(
    src: &str,
    dst: &str,
    sep: &str,
    max_total_chars: usize,
) -> (String, String) {
    let sep_chars = sep.chars().count();
    let src_len = src.chars().count();
    let dst_len = dst.chars().count();
    if src_len + sep_chars + dst_len <= max_total_chars {
        return (src.to_owned(), dst.to_owned());
    }

    let budget = max_total_chars.saturating_sub(sep_chars);
    let half = budget / 2;
    let other_half = budget - half;

    let (src_budget, dst_budget) = if src_len <= half {
        (src_len, budget - src_len)
    } else if dst_len <= other_half {
        (budget - dst_len, dst_len)
    } else {
        (half, other_half)
    };

    (
        condense_middle(src, src_budget),
        condense_middle(dst, dst_budget),
    )
}

/// Formats `src<sep>dst` within `max_total_chars`, sharing unused budget from a
/// short endpoint with the longer endpoint before condensing either middle.
fn condense_path_pair_with_sep(src: &str, dst: &str, sep: &str, max_total_chars: usize) -> String {
    let (left, right) = condense_path_pair_parts(src, dst, sep, max_total_chars);
    format!("{left}{sep}{right}")
}

/// Formats `src → dst` within `max_total_chars`, sharing unused budget from a
/// short endpoint with the longer endpoint before condensing either middle.
fn condense_path_pair(src: &str, dst: &str, max_total_chars: usize) -> String {
    condense_path_pair_with_sep(src, dst, " → ", max_total_chars)
}

#[cfg(test)]
mod tests {
    use super::{condense_middle, condense_path_pair};

    #[test]
    fn condense_middle_preserves_short_and_shrinks_long_middle() {
        assert_eq!(condense_middle("clk", 10), "clk");
        let long = "top_module/sub_unit/pipeline_stage/reg_data_q[15]";
        let condensed = condense_middle(long, 20);
        assert_eq!(condensed.chars().count(), 20);
        assert!(condensed.starts_with("top_mod"));
        assert!(condensed.ends_with("data_q[15]"));
        assert!(condensed.contains('…'));
    }

    #[test]
    fn condense_path_pair_shares_unused_budget_with_longer_side() {
        assert_eq!(condense_path_pair("a.q", "b.d", 40), "a.q → b.d");

        let long_dst = "top/very_deep_hierarchy/sub_module/stage_3/reg_out_q[31]";
        let pair = condense_path_pair("btn", long_dst, 40);
        assert_eq!(pair.chars().count(), 40);
        assert!(pair.starts_with("btn → top/"));
        assert!(pair.ends_with("reg_out_q[31]"));
    }

    #[test]
    fn condense_path_pair_condenses_both_long_endpoints() {
        let long_src = "top/module_alpha/datapath/counter_state_q[12]";
        let long_dst = "top/module_beta/output_mux/result_reg_q[12]";
        let pair = condense_path_pair(long_src, long_dst, 40);
        assert_eq!(pair.chars().count(), 40);
        let (left, right) = pair.split_once(" → ").expect("separator present");
        assert!(left.contains('…'));
        assert!(right.contains('…'));
        assert!(left.starts_with("top/"));
        assert!(right.ends_with("reg_q[12]"));
    }
}
