use std::path::Path;

use alchitry_diagnostics::{Diagnostic, FileId, Severity};
use gpui_kit::{
    base::{StyledExt, TestSupportExt},
    component::{
        ActiveTheme,
        dock::{BasePanel, Panel, PanelControl, PanelEvent},
        scroll::ScrollableElement,
    },
    *,
};

use crate::{
    panels::simulation::SimulationRunState,
    ui::{SmoothScrollExt, SmoothScrollHandle},
    workspace::{BuildState, SharedWorkspace, WorkspaceShell},
};

pub(crate) struct ProjectSummaryPanel {
    pub(crate) focus_handle: FocusHandle,
    pub(crate) shared: SharedWorkspace,
    pub(crate) shell: WeakEntity<WorkspaceShell>,
    pub(crate) scroll: SmoothScrollHandle,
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

impl ProjectSummaryPanel {
    pub(crate) fn problems(&self) -> Vec<SummaryProblem> {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return Vec::new();
        };
        let root = session.info.path.parent().map(Path::to_path_buf);
        let documents = self.shared.documents.borrow();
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
        diagnostics
            .into_iter()
            .map(|diagnostic| {
                let offset = u32::from(diagnostic.range.start()) as usize;
                let ip_core = session
                    .info
                    .ip_cores
                    .iter()
                    .find(|core| core.xci_file == Some(diagnostic.file));
                let location = match documents.get(diagnostic.file) {
                    Some(document) => {
                        let path = root
                            .as_deref()
                            .and_then(|root| document.path.strip_prefix(root).ok())
                            .unwrap_or(&document.path);
                        let (line, column) = line_column(&document.text, offset);
                        format!("{}:{line}:{column}", path.display())
                    }
                    None => match ip_core {
                        Some(core) => core
                            .xci
                            .as_deref()
                            .map(|xci| {
                                root.as_deref()
                                    .and_then(|root| xci.strip_prefix(root).ok())
                                    .unwrap_or(xci)
                                    .display()
                                    .to_string()
                            })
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
            })
            .collect()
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
        let timing_line = if let Some(timing) = timing {
            let mut label = format!(
                "Timing {}",
                if timing.constraints_met {
                    "met"
                } else {
                    "not met"
                }
            );
            if let Some(wns) = timing.wns_ns {
                label.push_str(&format!(" · WNS {wns:.3} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                label.push_str(&format!(" · TNS {tns:.3} ns"));
            }
            Some(
                div()
                    .id("summary-timing")
                    .test_support()
                    .aria_label(label.clone())
                    .text_color(if timing.constraints_met {
                        theme.success
                    } else {
                        theme.danger
                    })
                    .child(label),
            )
        } else if build_started && matches!(build_status.as_str(), "Succeeded" | "Previous build") {
            Some(
                div()
                    .id("summary-timing")
                    .test_support()
                    .aria_label("Timing report not found")
                    .text_color(muted)
                    .child("Timing report not found"),
            )
        } else {
            None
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
                        format!(
                            "Simulation · {passed} passed · {} failed",
                            failed + errored
                        )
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
            .child(div().flex().flex_wrap().gap_2().children(utilization_rows));
        let rows = problems.into_iter().enumerate().map(|(index, problem)| {
            let (label, color) = match problem.severity {
                Severity::Error => ("Error", theme.danger),
                Severity::Warning => ("Warning", theme.warning),
                Severity::Info => ("Info", theme.info),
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
                            .child(
                                div()
                                    .id("summary-problem-count")
                                    .test_support()
                                    .flex_none()
                                    .px_3()
                                    .pb_1()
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
                                    .id("summary-problems")
                                    .test_support()
                                    .flex_none()
                                    .px_1()
                                    .pb_2()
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
