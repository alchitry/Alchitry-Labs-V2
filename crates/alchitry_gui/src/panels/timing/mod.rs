mod clock_relationships;

use std::{cell::Cell, collections::BTreeSet, path::Path, rc::Rc};

use alchitry_build::{
    ResolvedLucidLocation, TimingCheckType, TimingDiagnosisKind, TimingHistoryEntry, TimingHopKind,
    TimingPath, TimingStatus, TimingSummary, TimingToolchain, read_timing_history,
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
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Icon, IconName, Sizable,
        button::{Button, ButtonVariants},
        dock::{BasePanel, Panel, PanelControl, PanelEvent, TabGroup},
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    ui::{
        SmoothScrollHandle, fading_tab_close_button, smooth_vertical_scroll_region,
        tab_close_button,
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
    #[default]
    All,
    Setup,
    Hold,
    PulseWidth,
}

impl CheckFilter {
    fn matches(self, kind: TimingCheckType) -> bool {
        match self {
            Self::All => true,
            Self::Setup => kind == TimingCheckType::Setup,
            Self::Hold => kind == TimingCheckType::Hold,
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
    show_raw_names: bool,
    highlight_in_editor: bool,
    selected_path_index: Option<usize>,
    baseline_history_index: Option<usize>,
    cached_history: Option<(CachedTimingHistoryKey, Vec<TimingHistoryEntry>)>,
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    main_scroll: SmoothScrollHandle,
    paths_list_scroll: SmoothScrollHandle,
    path_detail_scroll: SmoothScrollHandle,
    status_notice: Option<String>,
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
                let timing = this.current_timing();
                this.sync_editor_highlight(timing.as_ref(), cx);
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
            check_filter: CheckFilter::All,
            failing_only: false,
            clock_filter: None,
            sort_by: PathSort::Slack,
            show_raw_names: false,
            highlight_in_editor: false,
            selected_path_index: None,
            baseline_history_index: None,
            cached_history: None,
            search_input,
            _search_subscription: search_subscription,
            main_scroll: SmoothScrollHandle::default(),
            paths_list_scroll: SmoothScrollHandle::default(),
            path_detail_scroll: SmoothScrollHandle::default(),
            status_notice: None,
        }
    }

    pub(crate) fn notify_tab_group(&self, cx: &mut App) {
        if let Some(group) = &self.tab_group {
            let _ = group.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn current_timing(&self) -> Option<TimingSummary> {
        match self.shared.last_build.borrow().as_ref() {
            Some(BuildState::Succeeded { timing, .. })
            | Some(BuildState::Previous { timing, .. }) => timing.clone(),
            _ => None,
        }
    }

    fn live_constraints_and_ports(&self) -> (Option<ConstraintSet>, Option<TopPorts>) {
        let (board, top_ports) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return (None, None);
            };
            (session.info.board, session.analysis.top_ports())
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
        if files.is_empty() {
            return (None, top_ports);
        }
        let (set, _) = check_acf(&files, board, top_ports.as_ref());
        (Some(set), top_ports)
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

    fn render_clock_relationships(
        &self,
        pairs: &[ClockPairEntry],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if pairs.is_empty() {
            return None;
        }
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();

        Some(
            div()
                .id("timing-clock-relationships-section")
                .test_support()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_sm().font_semibold().child("Clock Relationships"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("Clocks default to Timed; mark unrelated domains Async or use async_fifo"),
                        ),
                )
                .child(
                    div()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .px_3()
                                .py_1p5()
                                .bg(muted)
                                .border_b_1()
                                .border_color(border)
                                .text_xs()
                                .font_semibold()
                                .text_color(muted_fg)
                                .child(div().flex_1().child("Clock Pair"))
                                .child(div().w(px(110.)).child("Relationship"))
                                .child(div().w(px(85.)).child("WNS"))
                                .child(div().w(px(110.)).child("Action")),
                        )
                        .children(pairs.iter().enumerate().map(|(i, pair)| {
                            let is_async = pair.state == ClockRelationState::Asynchronous;
                            let is_exclusive = pair.state == ClockRelationState::Exclusive;
                            let badge_color = match pair.state {
                                ClockRelationState::Timed if pair.unsafe_cdc => theme.danger,
                                ClockRelationState::Timed => theme.info,
                                ClockRelationState::Asynchronous => theme.warning,
                                ClockRelationState::Exclusive => muted_fg,
                            };
                            let clk_a = pair.clock_a.clone();
                            let clk_b = pair.clock_b.clone();
                            let make_async = !is_async;
                            div()
                                .id(("timing-clock-rel-row", i))
                                .test_support()
                                .flex()
                                .items_center()
                                .px_3()
                                .py_1p5()
                                .border_t_1()
                                .border_color(border.alpha(0.5))
                                .text_xs()
                                .child(
                                    div()
                                        .flex_1()
                                        .font_family(mono.clone())
                                        .text_color(theme.foreground)
                                        .child(format!("{} ↔ {}", pair.clock_a, pair.clock_b)),
                                )
                                .child(
                                    div().w(px(110.)).child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "timing-clock-rel-badge-{i}"
                                            )))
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
                                            .child(pair.state.label()),
                                    ),
                                )
                                .child(
                                    div()
                                        .w(px(85.))
                                        .font_family(mono.clone())
                                        .text_color(slack_color(pair.interaction_wns_ns, theme))
                                        .child(fmt_slack(pair.interaction_wns_ns)),
                                )
                                .child(div().w(px(110.)).child(if is_exclusive {
                                    div()
                                        .text_color(muted_fg)
                                        .child("Exclusive in ACF")
                                        .into_any_element()
                                } else {
                                    Button::new(SharedString::from(format!(
                                        "timing-clock-rel-toggle-{i}"
                                    )))
                                        .small()
                                        .outline()
                                        .label(if is_async { "Make Timed" } else { "Mark Async" })
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.toggle_clock_pair_async(
                                                clk_a.clone(),
                                                clk_b.clone(),
                                                make_async,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .into_any_element()
                                }))
                        })),
                )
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

    fn refresh_history_entries(&mut self) -> &[TimingHistoryEntry] {
        let Some(dir) = self.build_directory() else {
            self.cached_history = None;
            return &[];
        };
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
            self.cached_history = Some((key, entries));
        }
        self.cached_history
            .as_ref()
            .map(|(_, entries)| entries.as_slice())
            .unwrap_or(&[])
    }

    fn sync_editor_highlight(&self, timing: Option<&TimingSummary>, cx: &mut Context<Self>) {
        if !self.highlight_in_editor {
            if self.shared.timing_highlight.borrow().is_some() {
                *self.shared.timing_highlight.borrow_mut() = None;
                self.notify_shell(cx);
            }
            return;
        }
        let selected = timing.and_then(|t| self.resolve_selected_path(t, cx));
        let next = selected.map(TimingEditorHighlight::from_path);
        let changed = *self.shared.timing_highlight.borrow() != next;
        if changed {
            *self.shared.timing_highlight.borrow_mut() = next;
            self.notify_shell(cx);
        }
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

    fn filtered_paths<'a>(&self, timing: &'a TimingSummary, query: &str) -> Vec<&'a TimingPath> {
        let query = query.trim().to_ascii_lowercase();
        let loc_matches = |loc: &ResolvedLucidLocation, q: &str| {
            loc.display.to_ascii_lowercase().contains(q)
                || loc
                    .module
                    .as_deref()
                    .is_some_and(|m| m.to_ascii_lowercase().contains(q))
                || loc
                    .file
                    .as_deref()
                    .is_some_and(|f| f.to_ascii_lowercase().contains(q))
                || loc
                    .instance_path
                    .iter()
                    .any(|seg| seg.to_ascii_lowercase().contains(q))
        };
        let mut paths: Vec<&TimingPath> = timing
            .paths
            .iter()
            .filter(|p| {
                if !self.check_filter.matches(p.check_type) {
                    return false;
                }
                if self.failing_only && !p.is_failing() {
                    return false;
                }
                if let Some(clk) = &self.clock_filter {
                    let matches_clk = p.launch_clock.as_deref() == Some(clk.as_str())
                        || p.capture_clock.as_deref() == Some(clk.as_str());
                    if !matches_clk {
                        return false;
                    }
                }
                if !query.is_empty() {
                    let matches_endpoint_or_hop =
                        p.display_source().to_ascii_lowercase().contains(&query)
                            || p.display_destination()
                                .to_ascii_lowercase()
                                .contains(&query)
                            || p.source.to_ascii_lowercase().contains(&query)
                            || p.destination.to_ascii_lowercase().contains(&query)
                            || p.source_lucid
                                .as_ref()
                                .is_some_and(|l| loc_matches(l, &query))
                            || p.destination_lucid
                                .as_ref()
                                .is_some_and(|l| loc_matches(l, &query))
                            || p.hops.iter().any(|h| {
                                h.resource.to_ascii_lowercase().contains(&query)
                                    || h.lucid.as_ref().is_some_and(|l| loc_matches(l, &query))
                            });
                    if !matches_endpoint_or_hop {
                        return false;
                    }
                }
                true
            })
            .collect();

        paths.sort_by(|a, b| match self.sort_by {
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
        });
        paths
    }

    fn resolve_selected_path<'a>(
        &self,
        timing: &'a TimingSummary,
        cx: &App,
    ) -> Option<&'a TimingPath> {
        let query = self.search_input.read(cx).value().to_string();
        let paths = self.filtered_paths(timing, &query);
        self.selected_path_index
            .and_then(|idx| paths.iter().copied().find(|p| p.index == idx))
            .or_else(|| paths.first().copied())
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

    fn copy_summary(&mut self, timing: &TimingSummary, cx: &mut Context<Self>) {
        let mut out = String::new();
        out.push_str(&format!(
            "Timing Status: {} ({} · {})\n",
            timing.status.label(),
            timing.toolchain.label(),
            timing.report_stage.label()
        ));
        if let Some(warn) = &timing.marginal_warning {
            out.push_str(&format!("Warning: {warn}\n"));
        }
        if let Some(wns) = timing.wns_ns {
            out.push_str(&format!("WNS: {wns:+.3} ns"));
            if let Some(tns) = timing.tns_ns {
                out.push_str(&format!(" · TNS: {tns:+.3} ns"));
            }
            out.push('\n');
        }
        if let Some(whs) = timing.whs_ns() {
            out.push_str(&format!("WHS: {whs:+.3} ns\n"));
        }
        if let Some(fmax) = timing.estimated_fmax_mhz() {
            out.push_str(&format!("Est. Fmax: {fmax:.1} MHz\n"));
        }
        for path in timing.paths.iter().take(5) {
            out.push_str(&format!(
                "Path #{} [{}] slack={} : {} -> {}\n",
                path.index,
                path.check_type.label(),
                fmt_slack(path.slack_ns),
                path_source(path, self.show_raw_names),
                path_dest(path, self.show_raw_names),
            ));
        }
        cx.write_to_clipboard(ClipboardItem::new_string(out));
        self.status_notice = Some("Copied timing summary to clipboard.".to_owned());
        cx.notify();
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

        let shell_for_check = self.shell.clone();
        let shell_for_high = self.shell.clone();
        let shell_for_seed = self.shell.clone();
        let shell_for_vivado = self.shell.clone();
        let shell_for_raw = self.shell.clone();

        let timing_for_copy = timing.cloned();
        let timing_for_highlight = timing.cloned();
        let highlight_active = self.highlight_in_editor;

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(border)
            .bg(theme.tab_bar)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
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
                            .child(badge_label),
                    )
                    .children(subtitle.map(|text| {
                        div()
                            .id("timing-panel-toolchain-badge")
                            .test_support()
                            .text_xs()
                            .text_color(muted_fg)
                            .child(text)
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .when(timing.is_some(), |bar| {
                        bar.child(
                            Button::new("timing-highlight-toggle")
                                .small()
                                .outline()
                                .label(if highlight_active {
                                    "Hide Editor Highlights"
                                } else {
                                    "Highlight in Editor"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.highlight_in_editor = !this.highlight_in_editor;
                                    this.sync_editor_highlight(timing_for_highlight.as_ref(), cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .when_some(timing_for_copy, |bar, summary| {
                        bar.child(
                            Button::new("timing-copy-summary")
                                .small()
                                .outline()
                                .label("Copy Summary")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.copy_summary(&summary, cx);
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
                        Button::new("timing-run-check")
                            .small()
                            .outline()
                            .label("Timing Check")
                            .tooltip(
                                "Run place & route timing check without generating a bitstream",
                            )
                            .on_click(move |_, window, cx| {
                                let shell = shell_for_check.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = shell.update(cx, |shell, cx| {
                                        shell.start_timing_check(window, cx);
                                    });
                                });
                            }),
                    )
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
            )
            .into_any_element()
    }

    fn render_tab_bar(
        &self,
        timing: Option<&TimingSummary>,
        history_count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let active_bg = theme.accent;
        let active_fg = theme.accent_foreground;
        let muted = theme.muted_foreground;
        let hover_bg = theme.muted;
        let primary = theme.primary;

        let path_count = timing.map_or(0, |t| t.paths.len());
        let hotspot_count = timing.map_or(0, |t| t.module_hotspots.len());

        let tabs = [
            (
                "timing-tab-overview",
                TimingTab::Overview,
                "Overview & Clocks".to_owned(),
            ),
            (
                "timing-tab-paths",
                TimingTab::Paths,
                format!("Paths ({path_count})"),
            ),
            (
                "timing-tab-hotspots",
                TimingTab::Hotspots,
                format!("Module Hotspots ({hotspot_count})"),
            ),
            (
                "timing-tab-history",
                TimingTab::History,
                format!("History ({history_count})"),
            ),
        ];

        div()
            .flex()
            .items_center()
            .gap_1()
            .px_4()
            .py_1p5()
            .border_b_1()
            .border_color(border)
            .bg(theme.background)
            .children(tabs.into_iter().map(|(id, tab, label)| {
                let active = self.active_tab == tab;
                div()
                    .id(id)
                    .test_support()
                    .px_2p5()
                    .py_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(if active { primary } else { border })
                    .bg(if active { active_bg } else { theme.background })
                    .text_xs()
                    .font_medium()
                    .text_color(if active { active_fg } else { muted })
                    .cursor_pointer()
                    .when(!active, |el| el.hover(move |el| el.bg(hover_bg)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_tab = tab;
                        cx.notify();
                    }))
                    .child(label)
            }))
            .into_any_element()
    }

    fn render_marginal_banner(&self, timing: &TimingSummary, cx: &App) -> Option<AnyElement> {
        let warning = timing.marginal_warning.as_ref()?;
        let theme = cx.theme();
        Some(
            div()
                .id("timing-marginal-warning-banner")
                .test_support()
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
                    Icon::new(IconName::TriangleAlert)
                        .size(rems(1.0))
                        .text_color(theme.warning),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.warning)
                                .child(
                                    "Marginal Timing — Post-Route Physical Optimization Required",
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(warning.clone()),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_overview(&self, timing: &TimingSummary, cx: &mut Context<Self>) -> AnyElement {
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
                .p_3()
                .rounded_sm()
                .border_1()
                .border_color(border)
                .bg(muted)
                .flex()
                .flex_col()
                .gap_1()
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .child(div().text_xs().text_color(muted_fg).child(title))
                .child(
                    div()
                        .text_base()
                        .font_semibold()
                        .font_family(mono.clone())
                        .text_color(accent)
                        .child(primary_val),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(mono.clone())
                        .text_color(muted_fg)
                        .child(secondary_val),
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
            .child(metric_card(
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
                "Estimated maximum operating frequency on the worst clock domain",
            ))
            .child(metric_card(
                "timing-metric-failing",
                "Failing Endpoints",
                failing_total.to_string(),
                format!("{} paths captured", timing.paths.len()),
                failing_color,
                "Total failing timing endpoints across setup, hold, and pulse width",
            ));

        // Clocks table
        let clocks_section = if timing.clocks.is_empty() {
            div()
                .text_xs()
                .text_color(muted_fg)
                .child("No per-clock timing table reported by toolchain.")
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_semibold().child("Clock Domains"))
                .child(
                    div()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .px_3()
                                .py_1p5()
                                .bg(muted)
                                .border_b_1()
                                .border_color(border)
                                .text_xs()
                                .font_semibold()
                                .text_color(muted_fg)
                                .child(div().flex_1().child("Clock"))
                                .child(div().w(px(90.)).child("Target"))
                                .child(div().w(px(95.)).child("Est. Fmax"))
                                .child(div().w(px(85.)).child("WNS"))
                                .child(div().w(px(85.)).child("WHS"))
                                .child(div().w(px(70.)).child("Failing")),
                        )
                        .children(timing.clocks.iter().enumerate().map(|(i, clk)| {
                            let row_color = slack_color(clk.wns_ns, theme);
                            div()
                                .id(("timing-clock-row", i))
                                .flex()
                                .items_center()
                                .px_3()
                                .py_1p5()
                                .border_t_1()
                                .border_color(border.alpha(0.5))
                                .text_xs()
                                .font_family(mono.clone())
                                .child(
                                    div()
                                        .flex_1()
                                        .text_color(theme.foreground)
                                        .child(clk.name.clone()),
                                )
                                .child(
                                    div().w(px(90.)).text_color(muted_fg).child(
                                        clk.target_mhz()
                                            .map(|m| format!("{m:.1} MHz"))
                                            .unwrap_or_else(|| "—".to_owned()),
                                    ),
                                )
                                .child(
                                    div().w(px(95.)).text_color(theme.foreground).child(
                                        clk.estimated_fmax_mhz()
                                            .map(|m| format!("{m:.1} MHz"))
                                            .unwrap_or_else(|| "—".to_owned()),
                                    ),
                                )
                                .child(
                                    div()
                                        .w(px(85.))
                                        .text_color(row_color)
                                        .child(fmt_slack(clk.wns_ns)),
                                )
                                .child(
                                    div()
                                        .w(px(85.))
                                        .text_color(slack_color(clk.whs_ns, theme))
                                        .child(fmt_slack(clk.whs_ns)),
                                )
                                .child(
                                    div().w(px(70.)).text_color(muted_fg).child(
                                        clk.failing_endpoints
                                            .map(|f| f.to_string())
                                            .unwrap_or_else(|| "—".to_owned()),
                                    ),
                                )
                        })),
                )
        };

        // Top diagnoses across failing paths
        let mut diag_items: Vec<(String, String)> = Vec::new();
        for path in &timing.paths {
            for diag in &path.diagnoses {
                if !diag_items.iter().any(|(t, _)| t == &diag.badge) {
                    diag_items.push((diag.badge.clone(), diag.suggestion.clone()));
                }
            }
        }
        let diagnoses_section = (!diag_items.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_sm().font_semibold().child("Automated Diagnosis"))
                .children(diag_items.into_iter().map(|(title, suggestion)| {
                    div()
                        .p_2p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.warning.alpha(0.45))
                        .bg(theme.warning.alpha(0.08))
                        .flex()
                        .flex_col()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(theme.warning)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(suggestion),
                        )
                }))
        });

        // Clock interactions
        let interactions_section = (!timing.clock_interactions.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_semibold().child("Clock Interactions"))
                .child(div().rounded_sm().border_1().border_color(border).children(
                    timing.clock_interactions.iter().take(12).map(|ci| {
                        let color = if ci.unsafe_cdc {
                            theme.danger
                        } else {
                            theme.success
                        };
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_3()
                            .py_1()
                            .border_t_1()
                            .border_color(border.alpha(0.5))
                            .text_xs()
                            .font_family(mono.clone())
                            .child(format!("{} → {}", ci.from_clock, ci.to_clock))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(fmt_slack(ci.wns_ns))
                                    .child(
                                        div()
                                            .text_color(color)
                                            .child(ci.inter_clock_constraints.clone()),
                                    ),
                            )
                    }),
                ))
        });

        // Check timing warnings
        let warnings_section = (!timing.check_warnings.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child("Constraint & Check-Timing Warnings"),
                )
                .children(timing.check_warnings.iter().map(|warn| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(theme.warning.alpha(0.4))
                        .bg(theme.warning.alpha(0.06))
                        .text_xs()
                        .child(format!("{}: {}", warn.kind, warn.summary))
                        .child(
                            div()
                                .font_family(mono.clone())
                                .text_color(theme.warning)
                                .child(warn.count.to_string()),
                        )
                }))
        });

        let (constraints, _) = self.live_constraints_and_ports();
        let clock_pairs = collect_clock_pairs(constraints.as_ref(), Some(timing));
        let relationships_section = self.render_clock_relationships(&clock_pairs, cx);

        smooth_vertical_scroll_region(
            "timing-overview-scroll-region",
            "timing-overview-scroll",
            &self.main_scroll,
            div()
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
        .min_h_0()
        .into_any_element()
    }

    fn render_paths(&self, timing: &TimingSummary, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let hover_bg = theme.muted;
        let active_bg = theme.accent;
        let active_fg = theme.accent_foreground;
        let primary = theme.primary;

        let query = self.search_input.read(cx).value().to_string();
        let paths = self.filtered_paths(timing, &query);
        let selected = self
            .selected_path_index
            .and_then(|idx| paths.iter().copied().find(|p| p.index == idx))
            .or_else(|| paths.first().copied());

        let chip = |id: &'static str, label: &'static str, active: bool| {
            div()
                .id(id)
                .test_support()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .border_1()
                .border_color(if active { primary } else { border })
                .bg(if active { active_bg } else { theme.background })
                .text_xs()
                .text_color(if active { active_fg } else { muted_fg })
                .cursor_pointer()
                .when(!active, |el| el.hover(move |el| el.bg(hover_bg)))
                .child(label)
        };

        let filter_bar = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(border)
            .child(
                div()
                    .w(px(200.))
                    .child(Input::new(&self.search_input).small().cleanable(true)),
            )
            .child(
                chip(
                    "timing-filter-all",
                    "All",
                    self.check_filter == CheckFilter::All,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.check_filter = CheckFilter::All;
                    let current = this.current_timing();
                    this.sync_editor_highlight(current.as_ref(), cx);
                    cx.notify();
                })),
            )
            .child(
                chip(
                    "timing-filter-setup",
                    "Setup",
                    self.check_filter == CheckFilter::Setup,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.check_filter = CheckFilter::Setup;
                    let current = this.current_timing();
                    this.sync_editor_highlight(current.as_ref(), cx);
                    cx.notify();
                })),
            )
            .child(
                chip(
                    "timing-filter-hold",
                    "Hold",
                    self.check_filter == CheckFilter::Hold,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.check_filter = CheckFilter::Hold;
                    let current = this.current_timing();
                    this.sync_editor_highlight(current.as_ref(), cx);
                    cx.notify();
                })),
            )
            .child(
                chip(
                    "timing-filter-pulse-width",
                    "Pulse Width",
                    self.check_filter == CheckFilter::PulseWidth,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.check_filter = CheckFilter::PulseWidth;
                    let current = this.current_timing();
                    this.sync_editor_highlight(current.as_ref(), cx);
                    cx.notify();
                })),
            )
            .child(
                chip("timing-filter-failing", "Failing Only", self.failing_only).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.failing_only = !this.failing_only;
                        let current = this.current_timing();
                        this.sync_editor_highlight(current.as_ref(), cx);
                        cx.notify();
                    }),
                ),
            )
            .child(
                chip("timing-toggle-raw-names", "Raw Names", self.show_raw_names).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.show_raw_names = !this.show_raw_names;
                        cx.notify();
                    }),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .ml_auto()
                    .child(div().text_xs().text_color(muted_fg).child("Sort:"))
                    .child(
                        chip(
                            "timing-sort-slack",
                            "Slack",
                            self.sort_by == PathSort::Slack,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sort_by = PathSort::Slack;
                            let current = this.current_timing();
                            this.sync_editor_highlight(current.as_ref(), cx);
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "timing-sort-delay",
                            "Delay",
                            self.sort_by == PathSort::Delay,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sort_by = PathSort::Delay;
                            let current = this.current_timing();
                            this.sync_editor_highlight(current.as_ref(), cx);
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "timing-sort-levels",
                            "Levels",
                            self.sort_by == PathSort::Levels,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sort_by = PathSort::Levels;
                            let current = this.current_timing();
                            this.sync_editor_highlight(current.as_ref(), cx);
                            cx.notify();
                        })),
                    )
                    .child(
                        chip(
                            "timing-sort-route",
                            "Route %",
                            self.sort_by == PathSort::RoutePct,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.sort_by = PathSort::RoutePct;
                            let current = this.current_timing();
                            this.sync_editor_highlight(current.as_ref(), cx);
                            cx.notify();
                        })),
                    ),
            );

        let timing_clone_for_select = timing.clone();
        let list_pane = smooth_vertical_scroll_region(
            "timing-paths-list-region",
            "timing-paths-list",
            &self.paths_list_scroll,
            div()
                .flex()
                .flex_col()
                .p_2()
                .gap_1()
                .when(paths.is_empty(), |col| {
                    col.child(
                        div()
                            .p_4()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("No timing paths match the current filters."),
                    )
                })
                .children(paths.iter().map(|path| {
                    let is_selected = selected.is_some_and(|s| s.index == path.index);
                    let p_idx = path.index;
                    let s_color = slack_color(path.slack_ns, theme);
                    let timing_for_click = timing_clone_for_select.clone();
                    let src_label = path_source(path, self.show_raw_names).to_owned();
                    let dst_label = path_dest(path, self.show_raw_names).to_owned();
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

                    div()
                        .id(("timing-path-row", p_idx))
                        .test_support()
                        .p_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(if is_selected { primary } else { border })
                        .bg(if is_selected {
                            active_bg
                        } else {
                            theme.background
                        })
                        .cursor_pointer()
                        .when(!is_selected, |el| el.hover(move |el| el.bg(hover_bg)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_path_index = Some(p_idx);
                            this.sync_editor_highlight(Some(&timing_for_click), cx);
                            cx.notify();
                        }))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(mono.clone())
                                        .text_color(s_color)
                                        .child(format!("#{p_idx} · {}", fmt_slack(path.slack_ns))),
                                )
                                .child(div().text_xs().text_color(muted_fg).child(meta)),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(theme.foreground)
                                .overflow_x_hidden()
                                .child(format!("{src_label} → {dst_label}")),
                        )
                })),
        )
        .w(px(340.))
        .flex_shrink_0()
        .border_r_1()
        .border_color(border)
        .min_h_0();

        let detail_pane = if let Some(path) = selected {
            self.render_path_inspector(path, cx)
        } else {
            div()
                .flex_1()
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
            .min_h_0()
            .child(filter_bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(list_pane)
                    .child(detail_pane),
            )
            .into_any_element()
    }

    fn render_path_inspector(&self, path: &TimingPath, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted;
        let muted_fg = theme.muted_foreground;
        let mono = theme.mono_font_family.clone();
        let hover_bg = theme.muted;

        let src_loc = path.source_lucid.clone();
        let dst_loc = path.destination_lucid.clone();
        let src_text = path_source(path, self.show_raw_names).to_owned();
        let dst_text = path_dest(path, self.show_raw_names).to_owned();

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
        let delay_bar = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(muted_fg)
                    .child(split_label)
                    .child(format!(
                        "Data Path: {} · Req: {}",
                        fmt_ns(path.data_path_delay_ns),
                        fmt_ns(path.requirement_ns)
                    )),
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

        let (live_constraints, live_top_ports) = self.live_constraints_and_ports();
        let known_acf_clocks: BTreeSet<String> = live_constraints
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
                    live_top_ports.as_ref(),
                    live_constraints.as_ref(),
                )
            })
            .flatten();

        let diagnoses = (!path.diagnoses.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(path.diagnoses.iter().enumerate().map(|(diag_idx, d)| {
                    let show_async_fix =
                        d.kind == TimingDiagnosisKind::CrossClockDomain && cdc_clock_pair.is_some();
                    let async_pair = show_async_fix.then(|| cdc_clock_pair.clone()).flatten();
                    div()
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
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(theme.warning)
                                        .child(d.badge.clone()),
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
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.foreground)
                                .child(d.message.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child(format!("Suggestion: {}", d.suggestion)),
                        )
                }))
        });

        let untimed_quickfix = untimed_target.map(|(port_name, direction)| {
            let port_for_click = port_name.clone();
            div()
                .p_2()
                .rounded_sm()
                .border_1()
                .border_color(border)
                .bg(muted)
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .text_xs()
                        .text_color(muted_fg)
                        .child(format!(
                            "External I/O path involves top-level port `{port_name}`. If this pin is asynchronous (button, LED, reset, slow control), mark it untimed."
                        )),
                )
                .child(
                    Button::new("timing-quickfix-mark-untimed")
                        .xsmall()
                        .outline()
                        .label(format!("Mark `{port_name}` Untimed"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.mark_port_untimed(port_for_click.clone(), direction, window, cx);
                        })),
                )
        });

        let hops_table = if path.hops.is_empty() {
            div()
                .text_xs()
                .text_color(muted_fg)
                .child("No per-hop delay breakdown available for this path.")
        } else {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .child(format!("Data Path Breakdown ({} hops)", path.hops.len())),
                )
                .child(
                    div()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .px_2()
                                .py_1()
                                .bg(muted)
                                .border_b_1()
                                .border_color(border)
                                .text_xs()
                                .font_semibold()
                                .text_color(muted_fg)
                                .child(div().w(px(32.)).child("#"))
                                .child(div().w(px(58.)).child("Kind"))
                                .child(div().flex_1().child("Signal / Cell"))
                                .child(div().w(px(52.)).child("Fanout"))
                                .child(div().w(px(72.)).child("Delay")),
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
                            let raw_label = if !hop.resource.is_empty() {
                                hop.resource.clone()
                            } else {
                                hop.cell_type.clone().unwrap_or_else(|| "—".to_owned())
                            };
                            let display_name = if !self.show_raw_names {
                                hop.lucid
                                    .as_ref()
                                    .map(|l| l.display.clone())
                                    .unwrap_or(raw_label)
                            } else {
                                raw_label
                            };
                            let clickable = hop_loc.is_some();
                            let mut row = div()
                                .id(("timing-hop-row", i))
                                .flex()
                                .items_center()
                                .px_2()
                                .py_1()
                                .border_t_1()
                                .border_color(border.alpha(0.5))
                                .text_xs()
                                .font_family(mono.clone());
                            if let Some(loc) = hop_loc {
                                row = row
                                    .cursor_pointer()
                                    .hover(move |r| r.bg(hover_bg))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.jump_to_lucid_location(&loc, window, cx);
                                    }));
                            }
                            row.child(
                                div()
                                    .w(px(32.))
                                    .text_color(muted_fg)
                                    .child((i + 1).to_string()),
                            )
                            .child(div().w(px(58.)).text_color(kind_color).child(kind_label))
                            .child(
                                div()
                                    .flex_1()
                                    .text_color(if clickable {
                                        theme.primary
                                    } else {
                                        theme.foreground
                                    })
                                    .overflow_x_hidden()
                                    .child(display_name),
                            )
                            .child(
                                div().w(px(52.)).text_color(muted_fg).child(
                                    hop.fanout
                                        .map(|f| f.to_string())
                                        .unwrap_or_else(|| "—".to_owned()),
                                ),
                            )
                            .child(
                                div()
                                    .w(px(72.))
                                    .text_color(theme.foreground)
                                    .child(fmt_ns(hop.incr_delay_ns)),
                            )
                        })),
                )
        };

        smooth_vertical_scroll_region(
            "timing-path-detail-region",
            "timing-path-detail",
            &self.path_detail_scroll,
            div()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(slack_color(path.slack_ns, theme))
                                .child(format!(
                                    "Path #{} · {} · Slack {}",
                                    path.index,
                                    path.check_type.label(),
                                    fmt_slack(path.slack_ns)
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .text_color(muted_fg)
                                .child(format!(
                                    "{} → {}",
                                    path.launch_clock.as_deref().unwrap_or("—"),
                                    path.capture_clock.as_deref().unwrap_or("—"),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .bg(muted)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .child(format!("From: {src_text}")),
                                )
                                .when_some(src_loc, |row, loc| {
                                    row.child(
                                        Button::new("timing-jump-source")
                                            .xsmall()
                                            .outline()
                                            .label("Jump to Source")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.jump_to_lucid_location(&loc, window, cx);
                                            })),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .child(format!("To:   {dst_text}")),
                                )
                                .when_some(dst_loc, |row, loc| {
                                    row.child(
                                        Button::new("timing-jump-dest")
                                            .xsmall()
                                            .outline()
                                            .label("Jump to Dest")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.jump_to_lucid_location(&loc, window, cx);
                                            })),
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
                    let lucid_file = hs.file.clone();
                    div()
                        .id(("timing-hotspot-row", i))
                        .p_3()
                        .rounded_sm()
                        .border_1()
                        .border_color(border)
                        .bg(muted)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(mono.clone())
                                        .child(format!(
                                            "{} ({})",
                                            hs.instance_path, hs.module_name
                                        )),
                                )
                                .child(div().text_xs().text_color(muted_fg).child(format!(
                                    "{} failing / {} total paths · Worst slack: {}",
                                    hs.failing_paths,
                                    hs.total_paths,
                                    fmt_slack(hs.worst_slack_ns)
                                ))),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .font_family(mono.clone())
                                        .text_color(s_color)
                                        .child(fmt_slack(hs.worst_slack_ns)),
                                )
                                .child(
                                    Button::new(("timing-hotspot-filter", i))
                                        .xsmall()
                                        .outline()
                                        .label("Filter Paths")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.search_input.update(cx, |input, cx| {
                                                input.set_value(module_query.clone(), window, cx);
                                            });
                                            this.active_tab = TimingTab::Paths;
                                            let current = this.current_timing();
                                            this.sync_editor_highlight(current.as_ref(), cx);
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
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child("Build Timing History & Compare"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("Click any run to use it as the comparison baseline."),
                        ),
                )
                .when(entries.is_empty(), |col| {
                    col.child(
                        div()
                            .text_xs()
                            .text_color(muted_fg)
                            .child("No recorded build history yet. Run a build to start tracking timing trends."),
                    )
                })
                .when(!entries.is_empty(), |col| {
                    col.child(
                        div()
                            .rounded_sm()
                            .border_1()
                            .border_color(border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .px_3()
                                    .py_1p5()
                                    .bg(muted)
                                    .border_b_1()
                                    .border_color(border)
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted_fg)
                                    .child(div().w(px(55.)).child("Run"))
                                    .child(div().w(px(110.)).child("Toolchain"))
                                    .child(div().w(px(95.)).child("Status"))
                                    .child(div().w(px(90.)).child("WNS"))
                                    .child(div().w(px(90.)).child("Δ WNS"))
                                    .child(div().w(px(90.)).child("Fmax"))
                                    .child(div().flex_1().child("Strategy")),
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
                                    .flex()
                                    .items_center()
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
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.baseline_history_index = Some(idx);
                                        cx.notify();
                                    }))
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .child(div().w(px(55.)).child(if is_baseline {
                                        format!("#{} *", idx + 1)
                                    } else {
                                        format!("#{}", idx + 1)
                                    }))
                                    .child(
                                        div()
                                            .w(px(110.))
                                            .text_color(muted_fg)
                                            .child(entry.toolchain.label()),
                                    )
                                    .child(
                                        div()
                                            .w(px(95.))
                                            .text_color(status_color)
                                            .child(entry.status.label()),
                                    )
                                    .child(
                                        div()
                                            .w(px(90.))
                                            .text_color(slack_color(entry.wns_ns, theme))
                                            .child(fmt_slack(entry.wns_ns)),
                                    )
                                    .child(div().w(px(90.)).text_color(delta_color).child(
                                        if is_baseline {
                                            "baseline".to_owned()
                                        } else {
                                            delta_wns
                                                .map(|d| format!("{d:+.3} ns"))
                                                .unwrap_or_else(|| "—".to_owned())
                                        },
                                    ))
                                    .child(div().w(px(90.)).child(
                                        entry
                                            .fmax_mhz
                                            .map(|f| format!("{f:.1} MHz"))
                                            .unwrap_or_else(|| "—".to_owned()),
                                    ))
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_color(muted_fg)
                                            .child(entry.strategy.clone()),
                                    )
                            })),
                    )
                }),
        )
        .flex_1()
        .min_h_0()
        .into_any_element()
    }
}

impl Render for TimingPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = cx.theme().background;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted;
        let muted_fg = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let timing = self.current_timing();
        if self.highlight_in_editor {
            self.sync_editor_highlight(timing.as_ref(), cx);
        }
        let history_entries = self.refresh_history_entries().to_vec();
        let history_count = history_entries.len();

        let body = match timing.as_ref() {
            Some(summary) => match self.active_tab {
                TimingTab::Overview => self.render_overview(summary, cx),
                TimingTab::Paths => self.render_paths(summary, cx),
                TimingTab::Hotspots => self.render_hotspots(summary, cx),
                TimingTab::History => self.render_history(&history_entries, cx),
            },
            None => {
                if self.active_tab == TimingTab::History {
                    self.render_history(&history_entries, cx)
                } else {
                    let shell_build = self.shell.clone();
                    let (constraints, _) = self.live_constraints_and_ports();
                    let clock_pairs = collect_clock_pairs(constraints.as_ref(), None);
                    let relationships_section = self.render_clock_relationships(&clock_pairs, cx);
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .p_6()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child("No Timing Report Available"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted_fg)
                                .child("Build the project or run a fast Timing Check to inspect clocks, critical paths, and module hotspots."),
                        )
                        .child(
                            Button::new("timing-empty-run-check")
                                .primary()
                                .small()
                                .label("Run Timing Check")
                                .on_click(move |_, window, cx| {
                                    let shell = shell_build.clone();
                                    window.defer(cx, move |window, cx| {
                                        let _ = shell.update(cx, |shell, cx| {
                                            shell.start_timing_check(window, cx);
                                        });
                                    });
                                }),
                        )
                        .when_some(relationships_section, |container, rel| {
                            container.child(div().w_full().max_w(px(640.)).pt_4().child(rel))
                        })
                        .into_any_element()
                }
            }
        };

        let header = self.render_header(timing.as_ref(), cx);
        let tab_bar = self.render_tab_bar(timing.as_ref(), history_count, cx);

        div()
            .id("timing-analyzer-panel")
            .test_support()
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(bg)
            .text_color(fg)
            .child(header)
            .child(tab_bar)
            .children(self.status_notice.clone().map(|notice| {
                div()
                    .px_4()
                    .py_1()
                    .bg(muted)
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted_fg)
                    .child(notice)
            }))
            .child(body)
    }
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

fn path_source(path: &TimingPath, raw: bool) -> &str {
    if raw && !path.source.is_empty() {
        path.source.as_str()
    } else {
        path.display_source()
    }
}

fn path_dest(path: &TimingPath, raw: bool) -> &str {
    if raw && !path.destination.is_empty() {
        path.destination.as_str()
    } else {
        path.display_destination()
    }
}

fn slack_color(slack: Option<f64>, theme: &gpui_kit::component::Theme) -> Hsla {
    match slack {
        Some(s) if s < 0.0 => theme.danger,
        Some(s) if s < 0.25 => theme.warning,
        Some(_) => theme.success,
        None => theme.muted_foreground,
    }
}
