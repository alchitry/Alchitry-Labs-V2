use std::path::Path;

use alchitry_diagnostics::{Diagnostic, FileId, Severity};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Sizable,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
    },
    prelude::FluentBuilder as _,
    *,
};

use crate::{
    panels::simulation::SimulationRunState,
    ui::{SmoothScrollExt, SmoothScrollHandle},
    workspace::{BuildState, SharedWorkspace, WorkspaceShell},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProblemSeverityFilter {
    #[default]
    All,
    Errors,
    Warnings,
}

impl ProblemSeverityFilter {
    pub(crate) fn matches(self, severity: Severity) -> bool {
        match self {
            Self::All => true,
            Self::Errors => severity == Severity::Error,
            Self::Warnings => severity == Severity::Warning,
        }
    }
}

pub(crate) struct ProjectSummaryPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
    pub(crate) shell: WeakEntity<WorkspaceShell>,
    pub(crate) scroll: SmoothScrollHandle,
    pub(crate) severity_filter: ProblemSeverityFilter,
    pub(crate) filter_input: Entity<InputState>,
    _filter_subscription: Subscription,
}

/// One live analysis problem as listed in the project summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SummaryProblem {
    pub(crate) file: FileId,
    pub(crate) offset: usize,
    pub(crate) severity: Severity,
    pub(crate) message: String,
    pub(crate) location: String,
    pub(crate) regenerate_ip_core: Option<String>,
}

fn severity_rank(severity: Severity) -> u8 {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Info => 2,
    }
}

pub(crate) fn filter_problems(
    problems: &[SummaryProblem],
    severity: ProblemSeverityFilter,
    query: &str,
) -> Vec<SummaryProblem> {
    let query = query.trim().to_ascii_lowercase();
    problems
        .iter()
        .filter(|problem| {
            severity.matches(problem.severity)
                && (query.is_empty()
                    || problem.message.to_ascii_lowercase().contains(&query)
                    || problem.location.to_ascii_lowercase().contains(&query))
        })
        .cloned()
        .collect()
}

impl ProjectSummaryPanel {
    pub(crate) fn new(
        shared: SharedWorkspace,
        shell: WeakEntity<WorkspaceShell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter problems…"));
        let filter_subscription = cx.subscribe(&filter_input, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            focus_handle: cx.focus_handle(),
            shared,
            shell,
            scroll: SmoothScrollHandle::default(),
            severity_filter: ProblemSeverityFilter::All,
            filter_input,
            _filter_subscription: filter_subscription,
        }
    }

    pub(crate) fn set_severity_filter(
        &mut self,
        filter: ProblemSeverityFilter,
        cx: &mut Context<Self>,
    ) {
        if self.severity_filter != filter {
            self.severity_filter = filter;
            cx.notify();
        }
    }

    pub(crate) fn problems(&self) -> Vec<SummaryProblem> {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return Vec::new();
        };
        let documents = self.shared.documents.borrow();
        collect_summary_problems(session, &documents)
    }

    #[cfg(test)]
    pub(crate) fn filtered_problems(&self, cx: &App) -> Vec<SummaryProblem> {
        let all = self.problems();
        let query = self.filter_input.read(cx).value();
        filter_problems(&all, self.severity_filter, &query)
    }
}

fn collect_summary_problems(
    session: &crate::services::project::ProjectSession,
    documents: &crate::services::document::DocumentStore,
) -> Vec<SummaryProblem> {
    let root = session.info.path.parent().map(Path::to_path_buf);
    let mut diagnostics: Vec<Diagnostic> = session.analysis.diagnostics();
    diagnostics.sort_by_key(|diagnostic| {
        let path = documents
            .get(diagnostic.file)
            .map(|document| document.path.clone())
            .or_else(|| {
                session
                    .info
                    .ip_cores
                    .iter()
                    .find(|core| core.xci_file == Some(diagnostic.file))
                    .and_then(|core| core.xci.clone())
            });
        (
            severity_rank(diagnostic.severity),
            path,
            diagnostic.range.start(),
        )
    });
    let mut missing_problems: Vec<SummaryProblem> = documents
        .iter()
        .filter(|document| {
            !document.read_only
                && document.external_state
                    == crate::services::document::ExternalFileState::DeletedOnDisk
        })
        .map(|document| SummaryProblem {
            file: document.id,
            offset: 0,
            severity: Severity::Error,
            message: "File was deleted on disk.".to_owned(),
            location: format_summary_path(&document.path, root.as_deref()),
            regenerate_ip_core: None,
        })
        .collect();
    missing_problems.sort_by(|left, right| left.location.cmp(&right.location));

    missing_problems.extend(diagnostics.into_iter().map(|diagnostic| {
        let offset = u32::from(diagnostic.range.start()) as usize;
        let ip_core = session
            .info
            .ip_cores
            .iter()
            .find(|core| core.xci_file == Some(diagnostic.file));
        let location = match documents.get(diagnostic.file) {
            Some(document) => {
                let path = format_summary_path(&document.path, root.as_deref());
                let (line, column) = line_column(&document.text, offset);
                format!("{path}:{line}:{column}")
            }
            None => match ip_core {
                Some(core) => core
                    .xci
                    .as_deref()
                    .map(|xci| format_summary_path(xci, root.as_deref()))
                    .unwrap_or_else(|| core.name.clone()),
                None => "Unknown file".to_owned(),
            },
        };
        let regenerate_ip_core = (diagnostic.code == alchitry_project::IP_PART_MISMATCH)
            .then(|| ip_core.map(|core| core.name.clone()))
            .flatten();
        SummaryProblem {
            file: diagnostic.file,
            offset,
            severity: diagnostic.severity,
            message: diagnostic.message,
            location,
            regenerate_ip_core,
        }
    }));
    missing_problems
}

fn format_summary_path(path: &Path, root: Option<&Path>) -> String {
    match root.and_then(|root| path.strip_prefix(root).ok()) {
        Some(relative) => relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
        None => path.display().to_string(),
    }
}

fn line_column(text: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    (line, before[line_start..].chars().count() + 1)
}

impl EventEmitter<PanelEvent> for ProjectSummaryPanel {}

impl Focusable for ProjectSummaryPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for ProjectSummaryPanel {
    fn panel_name(&self) -> &'static str {
        "ProjectSummaryPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn zoomable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for ProjectSummaryPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "Project Summary"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }
}

impl Render for ProjectSummaryPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return div()
                    .flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .child("Open or create a project to see its summary.")
                    .into_any_element();
            };
            let board = session
                .info
                .board
                .map(|board| board.name())
                .unwrap_or("Unknown");
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x_4()
                .gap_y_1()
                .child(
                    div()
                        .text_base()
                        .font_semibold()
                        .child(session.info.name.clone()),
                )
                .child(format!("Board: {board}"))
                .child(format!(
                    "Top module: {}",
                    session.info.top.as_deref().unwrap_or("Not selected")
                ))
                .child(format!("{} project files", session.info.files.len()))
        };
        let problems = self.problems();
        let errors = problems
            .iter()
            .filter(|problem| problem.severity == Severity::Error)
            .count();
        let warnings = problems
            .iter()
            .filter(|problem| problem.severity == Severity::Warning)
            .count();
        let plural = |count: usize, word: &str| {
            format!("{count} {word}{}", if count == 1 { "" } else { "s" })
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hover_bg = theme.muted;
        let (build_status, build_status_color, timing, utilization, build_started) =
            match self.shared.last_build.borrow().clone() {
                None => ("Not built".to_owned(), muted, None, None, false),
                Some(BuildState::Running) => {
                    ("Running".to_owned(), theme.warning, None, None, true)
                }
                Some(BuildState::Succeeded {
                    timing,
                    utilization,
                }) => (
                    "Succeeded".to_owned(),
                    theme.success,
                    timing,
                    utilization,
                    true,
                ),
                Some(BuildState::Previous {
                    timing,
                    utilization,
                }) => (
                    "Previous build".to_owned(),
                    muted,
                    timing,
                    utilization,
                    true,
                ),
                Some(BuildState::Failed(error)) => {
                    (format!("Failed: {error}"), theme.danger, None, None, true)
                }
                Some(BuildState::Cancelled) => {
                    ("Cancelled".to_owned(), theme.warning, None, None, true)
                }
            };
        let status_line = div()
            .id("summary-build-status")
            .test_support()
            .aria_label(format!("Build status: {build_status}"))
            .text_color(build_status_color)
            .child(format!("Build · {build_status}"));
        let (timing_line, timing_marginal_line, timing_path_line) = if let Some(timing) = timing {
            let is_failed = timing.is_failed();
            let is_marginal = timing.is_marginal();
            let is_unconstrained = !is_failed && !timing.constraints_met;
            let multi_clock = timing.has_multiple_clocks();
            let mut label = if multi_clock {
                format!(
                    "Timing {}",
                    if is_failed {
                        "failed"
                    } else if is_unconstrained {
                        "unconstrained"
                    } else if is_marginal {
                        "passed (marginal)"
                    } else {
                        "passed"
                    }
                )
            } else {
                format!(
                    "Timing {}",
                    if is_failed {
                        "not met"
                    } else if is_unconstrained {
                        "unconstrained"
                    } else if is_marginal {
                        "met (marginal)"
                    } else {
                        "met"
                    }
                )
            };
            if multi_clock {
                label.push_str(&format!(" · {} clocks", timing.clocks.len()));
            }
            if let Some(wns) = timing.wns_ns {
                label.push_str(&format!(" · WNS {wns:.3} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                label.push_str(&format!(" · TNS {tns:.3} ns"));
            }
            if !multi_clock && let Some(fmax) = timing.estimated_fmax_mhz() {
                label.push_str(&format!(" · Fmax {fmax:.1} MHz"));
            }
            let failing_count = timing.total_failing_endpoints();
            if failing_count > 0 {
                label.push_str(&format!(
                    " · {} failing endpoint{}",
                    failing_count,
                    if failing_count == 1 { "" } else { "s" }
                ));
            }
            let timing_color = if is_failed {
                theme.danger
            } else if is_unconstrained {
                muted
            } else if is_marginal {
                theme.warning
            } else {
                theme.success
            };
            let shell_for_timing = self.shell.clone();
            let shell_for_path = self.shell.clone();
            let marginal_line = timing.marginal_warning.as_ref().map(|warn| {
                div()
                    .id("summary-timing-marginal-warning")
                    .test_support()
                    .aria_label(warn.clone())
                    .text_xs()
                    .text_color(theme.warning)
                    .child(format!("⚠ {warn}"))
            });
            let path_line = timing
                .paths
                .first()
                .map(|path| {
                    let endpoints =
                        format!("{} → {}", path.display_source(), path.display_destination());
                    (endpoints, path.data_path_delay_ns, path.logic_levels)
                })
                .or_else(|| {
                    timing.worst_path.as_ref().and_then(|path| {
                        let src = path
                            .lucid_source
                            .as_ref()
                            .map(|ep| ep.display.as_str())
                            .or(path.source.as_deref());
                        let dst = path
                            .lucid_destination
                            .as_ref()
                            .map(|ep| ep.display.as_str())
                            .or(path.destination.as_deref());
                        let endpoints = match (src, dst) {
                            (Some(src), Some(dst)) => format!("{src} → {dst}"),
                            (Some(src), None) => src.to_owned(),
                            (None, Some(dst)) => dst.to_owned(),
                            (None, None) => return None,
                        };
                        Some((endpoints, path.data_path_delay_ns, path.logic_levels))
                    })
                })
                .map(|(endpoints, delay, levels)| {
                    let mut detail = format!("Critical path: {endpoints}");
                    if let Some(delay) = delay {
                        detail.push_str(&format!(" · {delay:.2} ns"));
                    }
                    if let Some(levels) = levels {
                        detail.push_str(&format!(
                            " · {levels} logic level{}",
                            if levels == 1 { "" } else { "s" }
                        ));
                    }
                    div()
                        .id("summary-timing-path")
                        .test_support()
                        .aria_label(detail.clone())
                        .text_xs()
                        .text_color(if is_failed { theme.danger } else { muted })
                        .cursor_pointer()
                        .hover(move |row| row.bg(hover_bg))
                        .rounded_sm()
                        .px_1()
                        .on_click(move |_, window, cx| {
                            let shell = shell_for_path.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.open_timing_panel(window, cx);
                                });
                            });
                        })
                        .child(detail)
                });
            (
                Some(
                    div()
                        .id("summary-timing")
                        .test_support()
                        .aria_label(label.clone())
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .cursor_pointer()
                        .hover(move |row| row.bg(hover_bg))
                        .rounded_sm()
                        .px_1()
                        .on_click(move |_, window, cx| {
                            let shell = shell_for_timing.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = shell.update(cx, |shell, cx| {
                                    shell.open_timing_panel(window, cx);
                                });
                            });
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(timing_color)
                                .child(label),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .text_color(theme.primary)
                                .child("Inspect Timing →"),
                        ),
                ),
                marginal_line,
                path_line,
            )
        } else if build_started && matches!(build_status.as_str(), "Succeeded" | "Previous build") {
            (
                Some(
                    div()
                        .id("summary-timing")
                        .test_support()
                        .aria_label("Timing report not found")
                        .text_color(muted)
                        .child("Timing report not found"),
                ),
                None,
                None,
            )
        } else {
            (None, None, None)
        };
        let utilization_rows = utilization
            .map(|summary| {
                summary
                    .resources
                    .into_iter()
                    .enumerate()
                    .map(|(index, resource)| {
                        let percent = resource.percent();
                        let count = |value: f64| {
                            if value.fract() == 0.0 {
                                format!("{value:.0}")
                            } else {
                                format!("{value:.1}")
                            }
                        };
                        let label = match (resource.available, percent) {
                            (Some(available), Some(percent)) => format!(
                                "{} {} / {} ({percent:.1}%)",
                                resource.name,
                                count(resource.used),
                                count(available)
                            ),
                            (Some(available), None) => format!(
                                "{} {} / {}",
                                resource.name,
                                count(resource.used),
                                count(available)
                            ),
                            (None, _) => format!("{} {}", resource.name, count(resource.used)),
                        };
                        let bar_color = match percent {
                            Some(percent) if percent >= 100.0 => theme.danger,
                            Some(percent) if percent >= 80.0 => theme.warning,
                            Some(_) => theme.success,
                            None => muted,
                        };
                        let fraction = percent.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
                        let bar = div()
                            .id(format!("summary-utilization-bar-{index}"))
                            .test_support()
                            .w_full()
                            .h(px(3.))
                            .rounded_sm()
                            .bg(theme.border)
                            .overflow_hidden()
                            .child(
                                div()
                                    .id(format!("summary-utilization-fill-{index}"))
                                    .test_support()
                                    .h_full()
                                    .w(relative(fraction as f32))
                                    .bg(bar_color),
                            );
                        div()
                            .id(format!("summary-utilization-{index}"))
                            .test_support()
                            .aria_label(label.clone())
                            .flex()
                            .flex_col()
                            .gap_y_1()
                            .rounded_sm()
                            .bg(theme.muted)
                            .px_2()
                            .py_1()
                            .child(label)
                            .child(bar)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let sim_summary = {
            let sim = self.shared.simulation.borrow();
            let (passed, failed, errored, _) = sim.counts();
            match &sim.run_state {
                SimulationRunState::Running { .. } => {
                    Some(("Simulation · Running…".to_owned(), theme.warning))
                }
                SimulationRunState::Finished { .. } if !sim.tests.is_empty() => {
                    let ok = failed == 0 && errored == 0;
                    let text = if ok {
                        format!("Simulation · {passed} passed")
                    } else {
                        format!("Simulation · {passed} passed · {} failed", failed + errored)
                    };
                    Some((text, if ok { theme.success } else { theme.danger }))
                }
                SimulationRunState::Failed(err) => {
                    Some((format!("Simulation · Failed: {err}"), theme.danger))
                }
                _ => None,
            }
        };
        let sim_line = sim_summary.map(|(label, color)| {
            let shell = self.shell.clone();
            div()
                .id("summary-simulation-status")
                .test_support()
                .aria_label(label.clone())
                .text_color(color)
                .font_semibold()
                .cursor_pointer()
                .hover(move |row| row.bg(hover_bg))
                .rounded_sm()
                .px_1()
                .on_click(move |_, window, cx| {
                    let shell = shell.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.open_simulation_panel(window, cx);
                        });
                    });
                })
                .child(label)
        });
        let build_section = div()
            .flex()
            .flex_col()
            .gap_y_1()
            .child(status_line.font_semibold())
            .children(sim_line)
            .children(timing_line)
            .children(timing_marginal_line)
            .children(timing_path_line)
            .child(div().flex().flex_wrap().gap_2().children(utilization_rows));

        let border = theme.border;
        let bg = theme.background;
        let active_bg = theme.accent;
        let active_fg = theme.accent_foreground;
        let primary = theme.primary;
        let danger = theme.danger;
        let warning_color = theme.warning;
        let info_color = theme.info;
        let total_problems = problems.len();
        let filter_query = self.filter_input.read(cx).value().to_string();
        let filtered_problems = filter_problems(&problems, self.severity_filter, &filter_query);

        let filter_chip = |id: &'static str,
                           label: String,
                           aria: &'static str,
                           target: ProblemSeverityFilter,
                           accent: Option<Hsla>,
                           cx: &mut Context<Self>| {
            let active = self.severity_filter == target;
            let text_color = if active {
                active_fg
            } else {
                accent.unwrap_or(muted)
            };
            div()
                .id(id)
                .test_support()
                .aria_label(aria)
                .flex()
                .items_center()
                .h(rems(1.5))
                .px_2()
                .rounded_sm()
                .border_1()
                .border_color(if active { primary } else { border })
                .bg(if active { active_bg } else { bg })
                .text_xs()
                .text_color(text_color)
                .whitespace_nowrap()
                .cursor_pointer()
                .when(!active, |chip| chip.hover(move |chip| chip.bg(hover_bg)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_severity_filter(target, cx);
                }))
                .child(label)
        };

        let problems_header = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px_3()
            .pb_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("summary-problem-count")
                            .test_support()
                            .font_semibold()
                            .aria_label(format!(
                                "Problems: {}, {}",
                                plural(errors, "error"),
                                plural(warnings, "warning")
                            ))
                            .child(format!(
                                "Problems · {} · {}",
                                plural(errors, "error"),
                                plural(warnings, "warning")
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(filter_chip(
                                "summary-filter-all",
                                if total_problems > 0 {
                                    format!("All ({total_problems})")
                                } else {
                                    "All".to_owned()
                                },
                                "Filter problems: All",
                                ProblemSeverityFilter::All,
                                None,
                                cx,
                            ))
                            .child(filter_chip(
                                "summary-filter-errors",
                                if errors > 0 {
                                    format!("Errors ({errors})")
                                } else {
                                    "Errors".to_owned()
                                },
                                "Filter problems: Errors",
                                ProblemSeverityFilter::Errors,
                                (errors > 0).then_some(danger),
                                cx,
                            ))
                            .child(filter_chip(
                                "summary-filter-warnings",
                                if warnings > 0 {
                                    format!("Warnings ({warnings})")
                                } else {
                                    "Warnings".to_owned()
                                },
                                "Filter problems: Warnings",
                                ProblemSeverityFilter::Warnings,
                                (warnings > 0).then_some(warning_color),
                                cx,
                            )),
                    ),
            )
            .child(
                div().w(px(220.)).max_w_full().child(
                    Input::new(&self.filter_input)
                        .id("summary-problem-filter")
                        .small()
                        .cleanable(true),
                ),
            );

        let empty_filtered = (total_problems > 0 && filtered_problems.is_empty()).then(|| {
            div()
                .id("summary-problems-empty")
                .test_support()
                .px_2()
                .py_1()
                .text_color(muted)
                .child("No matching problems.")
        });

        let rows = filtered_problems
            .into_iter()
            .enumerate()
            .map(|(index, problem)| {
                let (label, color) = match problem.severity {
                    Severity::Error => ("Error", danger),
                    Severity::Warning => ("Warning", warning_color),
                    Severity::Info => ("Info", info_color),
                };
                let shell = self.shell.clone();
                let shared = self.shared.clone();
                let file = problem.file;
                let offset = problem.offset;
                let regenerate_ip_core = problem.regenerate_ip_core;
                div()
                    .id(("summary-problem", index))
                    .test_support()
                    .aria_label(format!("{label}: {}", problem.message))
                    .flex()
                    .items_baseline()
                    .gap_2()
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(move |row| row.bg(hover_bg))
                    // The label column scales with the window's rem size (which tracks the
                    // theme font size) so a larger UI font cannot split it onto two lines.
                    .child(
                        div()
                            .id(("summary-problem-label", index))
                            .test_support()
                            .flex_none()
                            .w(rems(4.))
                            .whitespace_nowrap()
                            .text_color(color)
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().child(problem.message))
                    .child(div().flex_none().text_color(muted).child(problem.location))
                    .on_click(move |_, window, cx| {
                        let shell = shell.clone();
                        let shared = shared.clone();
                        let regenerate_ip_core = regenerate_ip_core.clone();
                        // Navigate after this panel's listener has released it.
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| {
                                if let Some(core_name) = regenerate_ip_core {
                                    shell.request_regenerate_ip_core(&core_name, window, cx);
                                    return;
                                }
                                *shared.active_file.borrow_mut() = Some(file);
                                if let Some(panel) = shell.open_file(file, window, cx) {
                                    let editor = panel.read(cx).editor.clone();
                                    editor.update(cx, |state, cx| {
                                        let offset = offset.min(state.text().len());
                                        state.set_selected_range(offset..offset, cx);
                                    });
                                }
                            });
                        });
                    })
            });
        div()
            .id("project-summary-region")
            .test_support()
            .size_full()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                div()
                    .id("project-summary")
                    .test_support()
                    .size_full()
                    .min_h_0()
                    .child(
                        div()
                            .id("project-summary-scroll")
                            .size_full()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .text_sm()
                            .child(div().flex_none().px_3().pt_2().pb_1().child(header))
                            .child(div().flex_none().px_3().py_1().child(build_section))
                            .child(problems_header)
                            .child(
                                div()
                                    .id("summary-problems")
                                    .test_support()
                                    .flex_none()
                                    .px_1()
                                    .pb_2()
                                    .children(empty_filtered)
                                    .children(rows),
                            )
                            .smooth_scroll(&self.scroll),
                    ),
            )
            // Added to the fixed wrapper so the scrollbar stays in place while
            // scrolling and paints on top of the rows, including hover backgrounds.
            .vertical_scrollbar(self.scroll.scroll_handle())
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::{Diagnostic, FileId, Origin, Severity};
    use alchitry_library::ComponentLibrary;
    use alchitry_project::{
        FileRole, IP_PART_MISMATCH, IpCoreInfo, Language, ProjectFileInfo, ProjectInfo, Workspace,
    };
    use text_size::{TextRange, TextSize};

    use super::{collect_summary_problems, line_column};
    use crate::services::{
        analysis::AnalysisController, document::DocumentStore, project::ProjectSession,
    };

    fn make_diag(
        file: FileId,
        start: u32,
        severity: Severity,
        code: &'static str,
        message: &str,
    ) -> Diagnostic {
        Diagnostic {
            origin: Origin::Project,
            severity,
            code,
            message: message.to_owned(),
            file,
            range: TextRange::new(TextSize::from(start), TextSize::from(start + 1)),
            labels: Vec::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn line_column_handles_empty_oob_multibyte_mid_utf8_and_multiline() {
        assert_eq!(line_column("", 0), (1, 1));
        assert_eq!(line_column("", 99), (1, 1));

        let text = "ab\nc😀d\nef";
        assert_eq!(line_column(text, 0), (1, 1));
        assert_eq!(line_column(text, 2), (1, 3));
        assert_eq!(line_column(text, 3), (2, 1));
        let emoji_start = text.find('😀').unwrap();
        assert_eq!(line_column(text, emoji_start), (2, 2));
        // Mid-UTF-8 byte offset snaps back to the start of the scalar value.
        assert_eq!(line_column(text, emoji_start + 2), (2, 2));
        let after_emoji = emoji_start + '😀'.len_utf8();
        assert_eq!(line_column(text, after_emoji), (2, 3));
        assert_eq!(line_column(text, text.len() + 50), (3, 3));
    }

    #[test]
    fn problems_sort_strip_root_resolve_ip_and_unknown_locations_and_gate_regenerate() {
        let root = PathBuf::from("/tmp/demo_proj");
        let a_path = root.join("source").join("a.luc");
        let b_path = root.join("source").join("b.luc");
        let xci_path = root.join("cores").join("clk_wiz").join("clk_wiz.xci");

        let mut workspace = Workspace::new();
        let a_id = workspace
            .upsert_file(a_path.clone(), "line1\nline2", FileRole::Source)
            .unwrap();
        let b_id = workspace
            .upsert_file(b_path.clone(), "abc\ndef", FileRole::Source)
            .unwrap();
        let ip_xci_id = FileId(100);
        let ip_no_xci_id = FileId(101);
        let unknown_id = FileId(200);

        let info = ProjectInfo {
            path: root.join("demo.alp"),
            version: None,
            name: "demo".to_owned(),
            board: None,
            top: None,
            top_file: None,
            files: vec![
                ProjectFileInfo {
                    id: a_id,
                    path: a_path.clone(),
                    language: Language::Lucid,
                    role: FileRole::Source,
                },
                ProjectFileInfo {
                    id: b_id,
                    path: b_path.clone(),
                    language: Language::Lucid,
                    role: FileRole::Source,
                },
            ],
            ip_cores: vec![
                IpCoreInfo {
                    name: "clk_wiz".to_owned(),
                    stub: None,
                    xci: Some(xci_path.clone()),
                    xci_file: Some(ip_xci_id),
                    files: Vec::new(),
                    vlnv: None,
                    part: None,
                    sim_sources: Vec::new(),
                    generated: true,
                },
                IpCoreInfo {
                    name: "mig_core".to_owned(),
                    stub: None,
                    xci: None,
                    xci_file: Some(ip_no_xci_id),
                    files: Vec::new(),
                    vlnv: None,
                    part: None,
                    sim_sources: Vec::new(),
                    generated: false,
                },
            ],
            candidates: Vec::new(),
            bitstream_xdc: None,
        };
        let documents = DocumentStore::from_project(&workspace, &info);
        let diagnostics = vec![
            make_diag(b_id, 0, Severity::Info, "I001", "info b"),
            make_diag(a_id, 6, Severity::Warning, "W001", "warn a later"),
            make_diag(a_id, 0, Severity::Warning, "W002", "warn a earlier"),
            make_diag(b_id, 4, Severity::Error, "E001", "err b"),
            make_diag(
                ip_xci_id,
                0,
                Severity::Error,
                IP_PART_MISMATCH,
                "part mismatch",
            ),
            make_diag(ip_xci_id, 2, Severity::Error, "OTHER", "other ip err"),
            make_diag(
                ip_no_xci_id,
                0,
                Severity::Warning,
                IP_PART_MISMATCH,
                "mig mismatch",
            ),
            make_diag(unknown_id, 0, Severity::Info, "I002", "orphan"),
        ];
        let analysis = AnalysisController::new(workspace, [a_id, b_id], diagnostics, None);
        let session = ProjectSession {
            analysis,
            documents: DocumentStore::default(),
            info,
            component_library: ComponentLibrary::default(),
            diagnostic_count: 8,
            diagnostics_pending: false,
        };

        let problems = collect_summary_problems(&session, &documents);
        let summary: Vec<(&str, &str, Option<&str>)> = problems
            .iter()
            .map(|p| {
                (
                    p.message.as_str(),
                    p.location.as_str(),
                    p.regenerate_ip_core.as_deref(),
                )
            })
            .collect();

        assert_eq!(
            summary,
            vec![
                (
                    "part mismatch",
                    "cores/clk_wiz/clk_wiz.xci",
                    Some("clk_wiz")
                ),
                ("other ip err", "cores/clk_wiz/clk_wiz.xci", None),
                ("err b", "source/b.luc:2:1", None),
                ("mig mismatch", "mig_core", Some("mig_core")),
                ("warn a earlier", "source/a.luc:1:1", None),
                ("warn a later", "source/a.luc:2:1", None),
                ("orphan", "Unknown file", None),
                ("info b", "source/b.luc:1:1", None),
            ]
        );

        let mut documents = documents;
        documents.mark_external_state(
            a_id,
            crate::services::document::ExternalFileState::DeletedOnDisk,
        );
        let with_missing = collect_summary_problems(&session, &documents);
        assert_eq!(with_missing[0].file, a_id);
        assert_eq!(with_missing[0].severity, Severity::Error);
        assert_eq!(with_missing[0].message, "File was deleted on disk.");
        assert_eq!(with_missing[0].location, "source/a.luc");
    }

    #[test]
    fn filter_problems_filters_by_severity_and_case_insensitive_query() {
        use super::{ProblemSeverityFilter, SummaryProblem, filter_problems};

        let sample = vec![
            SummaryProblem {
                file: FileId(1),
                offset: 0,
                severity: Severity::Error,
                message: "Signal `err_sig` is driven multiple times".to_owned(),
                location: "source/alchitry_top.luc:9:9".to_owned(),
                regenerate_ip_core: None,
            },
            SummaryProblem {
                file: FileId(1),
                offset: 10,
                severity: Severity::Warning,
                message: "Signal `warn_sig` is never read".to_owned(),
                location: "source/alchitry_top.luc:3:9".to_owned(),
                regenerate_ip_core: None,
            },
            SummaryProblem {
                file: FileId(2),
                offset: 0,
                severity: Severity::Warning,
                message: "Unused clock input".to_owned(),
                location: "source/blinker.luc:1:15".to_owned(),
                regenerate_ip_core: None,
            },
        ];

        assert_eq!(
            filter_problems(&sample, ProblemSeverityFilter::All, "").len(),
            3
        );
        let only_errors = filter_problems(&sample, ProblemSeverityFilter::Errors, "");
        assert_eq!(only_errors.len(), 1);
        assert_eq!(only_errors[0].severity, Severity::Error);

        let only_warnings = filter_problems(&sample, ProblemSeverityFilter::Warnings, "");
        assert_eq!(only_warnings.len(), 2);
        assert!(
            only_warnings
                .iter()
                .all(|p| p.severity == Severity::Warning)
        );

        let by_location = filter_problems(&sample, ProblemSeverityFilter::All, "BLINKER.LUC");
        assert_eq!(by_location.len(), 1);
        assert_eq!(by_location[0].location, "source/blinker.luc:1:15");

        let combined = filter_problems(&sample, ProblemSeverityFilter::Warnings, "warn_sig");
        assert_eq!(combined.len(), 1);
        assert!(combined[0].message.contains("warn_sig"));

        assert!(filter_problems(&sample, ProblemSeverityFilter::Errors, "warn_sig").is_empty());
    }
}
