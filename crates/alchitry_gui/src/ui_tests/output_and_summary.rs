use std::fs;

use alchitry_build::{ResourceUsage, TimingSummary, UtilizationSummary};
use alchitry_sim::{TestKind, TestReport, TestStatus};
use gpui_kit::{
    AppContext, Entity, Focusable, TestAppContext, WindowHandle,
    base::Root,
    component::{dock::PanelId, input::EditorState},
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::simulation::SimulationRunState,
    services::{jobs::SimulationJobConfig, project::ProjectSession},
    workspace::{BuildState, WorkspaceShell},
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn setup_output_panel_with_lines(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Entity<EditorState>,
) {
    let (window_handle, shell) = workspace(cx);
    let output_editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                *shell.shared.status.borrow_mut() = "Build complete".to_owned();
                let mut lines = Vec::new();
                for index in 0..80 {
                    if index == 5 || index == 60 {
                        lines.push(format!("line {index:02}: needle match"));
                    } else {
                        lines.push(format!("line {index:02}: normal output message"));
                    }
                }
                *shell.shared.job_output.borrow_mut() = lines;
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);
            shell.read(cx).output_panel.read(cx).editor.clone()
        })
        .unwrap();
    (window_handle, shell, output_editor)
}

const DIAGNOSTICS_FIXTURE_SOURCE: &str = "module alchitry_top (input clk, output led[8]) {\n    sig err_sig[4]\n    sig warn_sig[4]\n    always {\n        led = 8b0\n        err_sig = 4b0\n        warn_sig = 4b0\n    }\n    always {\n        err_sig = 4b1\n    }\n}\n";

fn setup_project_with_diagnostics(
    cx: &mut TestAppContext,
) -> (TestDirectory, WindowHandle<Root>, Entity<WorkspaceShell>) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    fs::write(&top_path, DIAGNOSTICS_FIXTURE_SOURCE).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(1200.)));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);
    })
    .unwrap();
    (directory, window_handle, shell)
}

#[gpui_kit::test]
fn output_panel_is_readonly_and_supports_wheel_scroll_and_clipboard_copy(cx: &mut TestAppContext) {
    let (window_handle, _shell, output_editor) = setup_output_panel_with_lines(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let output_snapshot = window.find_by_label("Build Log");
        assert!(output_snapshot.visible());

        // Focus output and verify read-only rejects typed edits.
        let focus_handle = output_editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        let before = output_editor.read(cx).value().to_string();
        // The build log shows only job output, not the status line.
        assert!(before.starts_with("line 00:"));
        assert!(!before.contains("Build complete"));
        window.input("should-not-edit", cx);
        window.render_frame(cx);
        assert_eq!(output_editor.read(cx).value().as_ref(), before);

        // Populating job output while at the bottom tails to the end; reset to top to test scrolling down.
        assert!(output_editor.read(cx).scroll_y_f64() < -100.0);
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.set_scroll_y_f64(0.0, cx);
        });
        window.render_frame(cx);

        // Scrolling via mouse wheel moves viewport down.
        assert_eq!(output_editor.read(cx).scroll_y_f64(), 0.0);
        window.scroll(
            "output-region",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-300.))),
            cx,
        );
        window.render_frame(cx);
        let scrolled_y = output_editor.read(cx).scroll_y_f64();
        assert!(
            scrolled_y < -10.0,
            "expected output to scroll vertically, got {scrolled_y}"
        );

        // Selection and copy write selected text to the clipboard.
        let needle_start = before.find("line 05: needle match").unwrap();
        let needle_end = needle_start + "line 05: needle match".len();
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(needle_start..needle_end, cx);
        });
        window.render_frame(cx);
        window.press(&mod_key("c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("line 05: needle match".to_owned())
        );

        // Select All + Copy copies the full output text.
        window.press(&mod_key("a"), cx);
        window.press(&mod_key("c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(output_editor.read(cx).value().to_string())
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn output_panel_preserves_selection_and_scroll_on_append_and_tails_at_bottom(
    cx: &mut TestAppContext,
) {
    let (window_handle, shell, output_editor) = setup_output_panel_with_lines(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let before = output_editor.read(cx).value().to_string();
        let needle_start = before.find("line 05: needle match").unwrap();
        let needle_end = needle_start + "line 05: needle match".len();
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(needle_start..needle_end, cx);
            state.set_scroll_y_f64(-200.0, cx);
        });
        window.render_frame(cx);
        let pinned_scroll = output_editor.read(cx).scroll_y_f64();

        // Status or job output updates preserve non-empty selection and scrolled-up viewport.
        shell.update(cx, |shell, cx| {
            *shell.shared.status.borrow_mut() = "Analyzing top.luc".to_owned();
            shell
                .shared
                .job_output
                .borrow_mut()
                .push("line 80: appended".to_owned());
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(
            output_editor.read(cx).selected_value().as_ref(),
            "line 05: needle match"
        );
        assert!((output_editor.read(cx).scroll_y_f64() - pinned_scroll).abs() < 2.0);

        // When scrolled to the bottom without a selection, appended job output tails the bottom.
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.set_scroll_y_f64(-10_000.0, cx);
        });
        window.render_frame(cx);
        let bottom_before = output_editor.read(cx).scroll_y_f64();
        shell.update(cx, |shell, cx| {
            let mut output = shell.shared.job_output.borrow_mut();
            for extra in 81..90 {
                output.push(format!("line {extra:02}: trailing line"));
            }
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        let bottom_after = output_editor.read(cx).scroll_y_f64();
        assert!(
            bottom_after < bottom_before,
            "expected appended output to tail bottom ({bottom_after} < {bottom_before})"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn output_panel_search_finds_navigates_and_disables_replace_mode(cx: &mut TestAppContext) {
    let (window_handle, shell, output_editor) = setup_output_panel_with_lines(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        output_editor.update(cx, |state, cx| {
            state.set_selected_range(0..0, cx);
            state.set_scroll_y_f64(0.0, cx);
        });
        let search_bar = shell.read(cx).output_panel.read(cx).search_bar.clone();
        let focus_handle = output_editor.focus_handle(cx);
        window.focus(&focus_handle, cx);
        window.render_frame(cx);
        window.press(&mod_key("f"), cx);
        assert!(search_bar.read(cx).is_open());
        assert!(!search_bar.read(cx).replace_mode());

        // Replace shortcut must not enable replace mode on read-only output.
        let replace_shortcut = mod_key("r");
        window.press(&replace_shortcut, cx);
        assert!(!search_bar.read(cx).replace_mode());

        window.input("needle", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let search_bar = shell.read(cx).output_panel.read(cx).search_bar.clone();
        window.render_frame(cx);
        assert_eq!(search_bar.read(cx).query(cx), "needle");
        assert_eq!(search_bar.read(cx).match_count(), 2);
        assert_eq!(search_bar.read(cx).current_match_index(), 0);

        // Pressing Enter jumps to the second match on line 60 and scrolls down to it.
        window.press("enter", cx);
        assert_eq!(search_bar.read(cx).current_match_index(), 1);
        assert!(output_editor.read(cx).scroll_y_f64() < -100.0);

        window.press("escape", cx);
        assert!(!search_bar.read(cx).is_open());

        // Escape while focus is in the output editor also closes its open search bar.
        window.press(&mod_key("f"), cx);
        assert!(search_bar.read(cx).is_open());
        window.focus(&output_editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(!search_bar.read(cx).is_open());
    })
    .unwrap();
}

#[gpui_kit::test]
fn output_panel_fits_above_status_bar_and_tails_when_job_finishes(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let output_editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                *shell.shared.status.borrow_mut() = "Building project".to_owned();
                *shell.shared.job_output.borrow_mut() = Vec::new();
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);

            for chunk in 0..4 {
                shell.update(cx, |shell, cx| {
                    let mut out = shell.shared.job_output.borrow_mut();
                    for i in 0..20 {
                        out.push(format!("INFO: chunk {chunk} line {i:02} Vivado build step"));
                    }
                    shell.output_panel.update(cx, |_, cx| cx.notify());
                });
                window.render_frame(cx);
            }
            shell.update(cx, |shell, cx| {
                *shell.shared.status.borrow_mut() = "Build succeeded in 12.3s".to_owned();
                shell
                    .shared
                    .job_output
                    .borrow_mut()
                    .push("FINAL_BUILD_FINISHED_LINE".to_owned());
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            window.render_frame(cx);
            shell.read(cx).output_panel.read(cx).editor.clone()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let viewport = window.viewport_size();
        let status_bounds = window.find("workspace-status-bar").bounds();
        let output_region = window.find("output-region").bounds();
        let output_dock_bounds = shell.read(cx).output_dock_area.read(cx).bounds();
        assert!(
            (status_bounds.size.height - px(18. * 2.5)).abs() <= px(0.5),
            "expected a 2.5rem status bar, got {status_bounds:?}"
        );
        assert!(
            (status_bounds.bottom() - viewport.height).abs() <= px(0.5),
            "expected status bar flush with window bottom: status={status_bounds:?}, viewport={viewport:?}"
        );
        assert!(
            output_dock_bounds.bottom() <= status_bounds.top() + px(0.5),
            "output dock overlapped status bar: output={output_dock_bounds:?}, status={status_bounds:?}"
        );
        assert!(
            output_region.bottom() <= status_bounds.top() + px(0.5),
            "output region overlapped status bar: output={output_region:?}, status={status_bounds:?}"
        );

        let state = output_editor.read(cx);
        let input_bounds = state.input_bounds();
        let content_h = state.content_height_f64();
        let min_scroll_y = -(content_h - f64::from(f32::from(input_bounds.size.height))).max(0.0);
        assert!(
            (state.scroll_y_f64() - min_scroll_y).abs() <= 1.0,
            "expected output to tail to bottom ({min_scroll_y}), got {}",
            state.scroll_y_f64()
        );
        let text = state.value().to_string();
        let marker_start = text.find("FINAL_BUILD_FINISHED_LINE").unwrap();
        let last_line_bounds = state
            .range_to_bounds(&(marker_start..text.len()))
            .expect("expected final build line to have laid-out bounds");
        assert!(
            last_line_bounds.top() >= input_bounds.top() - px(0.5)
                && last_line_bounds.bottom() <= input_bounds.bottom() + px(0.5),
            "expected final build line inside input viewport: last={last_line_bounds:?}, input={input_bounds:?}"
        );
        assert!(
            last_line_bounds.bottom() <= status_bounds.top() + px(0.5),
            "expected final build line above status bar: last={last_line_bounds:?}, status={status_bounds:?}"
        );
    })
    .unwrap();

    // Resizing to a shorter window keeps the output dock above the status bar and inside the viewport.
    cx.simulate_window_resize(window_handle.into(), size(px(800.), px(400.)));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let viewport = window.viewport_size();
        let status_bounds = window.find("workspace-status-bar").bounds();
        let output_dock_bounds = shell.read(cx).output_dock_area.read(cx).bounds();
        let output_region = window.find("output-region").bounds();
        assert!(
            (status_bounds.size.height - px(18. * 2.5)).abs() <= px(0.5),
            "expected a 2.5rem status bar after resize, got {status_bounds:?}"
        );
        assert!(
            (status_bounds.bottom() - viewport.height).abs() <= px(0.5),
            "expected status bar at bottom after resize: status={status_bounds:?}, viewport={viewport:?}"
        );
        assert!(
            output_dock_bounds.bottom() <= status_bounds.top() + px(0.5),
            "output dock extended past status bar after resize: output={output_dock_bounds:?}, status={status_bounds:?}"
        );
        assert!(
            output_region.bottom() <= viewport.height + px(0.5),
            "output region clipped by window bottom after resize: output={output_region:?}, viewport={viewport:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn build_log_clears_between_jobs_and_excludes_analysis_problems(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            *shell.shared.job_output.borrow_mut() = vec!["old build line".to_owned()];
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
        window.render_frame(cx);

        assert!(window.find_by_label("Build Log").visible());
        let log = shell.read(cx).output_panel.read(cx).editor.clone();
        assert_eq!(log.read(cx).value().as_ref(), "old build line");

        // A new build clears the previous log before streaming its own lines.
        shell.update(cx, |shell, cx| {
            shell.shared.job_output.borrow_mut().clear();
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(log.read(cx).value().as_ref(), "");
        shell.update(cx, |shell, cx| {
            shell
                .shared
                .job_output
                .borrow_mut()
                .push("ERROR: new build failed".to_owned());
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(log.read(cx).value().as_ref(), "ERROR: new build failed");

        let problems = shell.read(cx).summary_panel.read(cx).problems();
        assert!(!problems.is_empty());
        for problem in &problems {
            assert!(
                !log.read(cx).value().contains(&problem.message),
                "analysis problems must not appear in the build log"
            );
        }
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_lists_sorted_problems_and_navigates_on_click(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let summary = shell.read(cx).summary_panel.clone();
        let problems = summary.read(cx).problems();
        assert!(
            problems
                .iter()
                .any(|problem| problem.severity == alchitry_diagnostics::Severity::Error),
            "expected an error problem: {problems:?}"
        );
        assert!(
            problems
                .iter()
                .any(|problem| problem.severity == alchitry_diagnostics::Severity::Warning),
            "expected a warning problem: {problems:?}"
        );
        assert_eq!(problems[0].severity, alchitry_diagnostics::Severity::Error);
        assert!(
            problems[0].location.starts_with("source/alchitry_top.luc:"),
            "expected project-relative location, got {}",
            problems[0].location
        );

        let count = window.find("summary-problem-count");
        assert!(count.visible());
        assert!(
            count
                .label()
                .is_some_and(|label| label.starts_with("Problems: ")),
            "unexpected problem count label: {:?}",
            count.label()
        );

        // Clicking a problem opens its file with the caret at the problem.
        let problem_row = window.find(("summary-problem", 0usize));
        assert!(
            problem_row.visible(),
            "first problem row is outside the viewport: {:?}",
            problem_row.bounds()
        );
        window.click(("summary-problem", 0usize), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let summary = shell.read(cx).summary_panel.clone();
        let first = summary.read(cx).problems()[0].clone();
        let panel = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == first.file)
            .map(|entry| entry.panel.clone())
            .expect("problem file should be open");
        let cursor = panel.read(cx).editor.read(cx).cursor();
        assert_eq!(cursor, first.offset);
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_displays_build_status_timing_and_utilization_bars(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(
            window
                .find("summary-build-status")
                .label()
                .is_some_and(|label| label.contains("Not built")),
            "expected the initial build status to be not built"
        );

        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(TimingSummary {
                    constraints_met: true,
                    wns_ns: Some(0.125),
                    tns_ns: Some(0.0),
                    ..Default::default()
                }),
                utilization: Some(UtilizationSummary {
                    resources: vec![
                        ResourceUsage {
                            name: "LUT".to_owned(),
                            used: 26.0,
                            available: Some(20_800.0),
                        },
                        ResourceUsage {
                            name: "IO".to_owned(),
                            used: 164.0,
                            available: Some(170.0),
                        },
                    ],
                }),
            });
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert!(
            window
                .find("summary-build-status")
                .label()
                .is_some_and(|label| label.contains("Succeeded")),
            "expected a successful build status"
        );
        assert!(
            window
                .find("summary-timing")
                .label()
                .is_some_and(|label| label.contains("Timing met") && label.contains("WNS")),
            "expected the timing report details"
        );
        assert!(
            window
                .find("summary-utilization-0")
                .label()
                .is_some_and(|label| label.contains("LUT 26 / 20800 (0.1%)")),
            "expected the LUT utilization details"
        );
        assert!(
            window
                .find("summary-utilization-1")
                .label()
                .is_some_and(|label| label.contains("IO 164 / 170 (96.5%)")),
            "expected the IO utilization details"
        );
        let utilization_card = window.find("summary-utilization-1").bounds();
        let bar = window.find("summary-utilization-bar-1").bounds();
        let fill = window.find("summary-utilization-fill-1").bounds();
        assert!(
            bar.size.width > px(100.),
            "utilization track should expand to the full content width: {bar:?}"
        );
        assert!(
            ((bar.left() - utilization_card.left()) - (utilization_card.right() - bar.right()))
                .abs()
                <= px(0.5),
            "utilization track should span the card's padded content width: {bar:?} vs {utilization_card:?}"
        );
        let fill_fraction = fill.size.width / bar.size.width;
        assert!(
            (fill_fraction - 164.0 / 170.0).abs() <= 0.01,
            "utilization fill should match 164/170 (96.5%), got {fill_fraction:.3}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_displays_failed_and_cancelled_build_states(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Failed(
                "Synthesis exited with code 1".to_owned(),
            ));
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("summary-build-status").label(),
            Some("Build status: Failed: Synthesis exited with code 1")
        );
        assert!(window.try_find("summary-timing").is_none());

        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Cancelled);
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("summary-build-status").label(),
            Some("Build status: Cancelled")
        );
        assert!(window.try_find("summary-timing").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_shows_timing_fallback_and_clamps_high_utilization_bars(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: None,
                utilization: Some(UtilizationSummary {
                    resources: vec![
                        ResourceUsage {
                            name: "LUT".to_owned(),
                            used: 85.0,
                            available: Some(100.0),
                        },
                        ResourceUsage {
                            name: "BRAM".to_owned(),
                            used: 120.0,
                            available: Some(100.0),
                        },
                    ],
                }),
            });
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);

        assert_eq!(
            window.find("summary-timing").label(),
            Some("Timing report not found")
        );
        assert_eq!(
            window.find("summary-utilization-0").label(),
            Some("LUT 85 / 100 (85.0%)")
        );
        assert_eq!(
            window.find("summary-utilization-1").label(),
            Some("BRAM 120 / 100 (120.0%)")
        );

        let warn_bar = window.find("summary-utilization-bar-0").bounds();
        let warn_fill = window.find("summary-utilization-fill-0").bounds();
        let warn_fraction = warn_fill.size.width / warn_bar.size.width;
        assert!(
            (warn_fraction - 0.85).abs() <= 0.01,
            "expected 85% warning utilization bar fill, got {warn_fraction:.3}"
        );

        let danger_bar = window.find("summary-utilization-bar-1").bounds();
        let danger_fill = window.find("summary-utilization-fill-1").bounds();
        let danger_fraction = danger_fill.size.width / danger_bar.size.width;
        assert!(
            (danger_fraction - 1.0).abs() <= 0.01,
            "expected >=100% danger utilization bar fill to clamp at 100%, got {danger_fraction:.3}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_simulation_status_click_opens_simulation_panel(cx: &mut TestAppContext) {
    let (directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(shell.read(cx).simulation_panels.is_empty());
        assert!(window.try_find("summary-simulation-status").is_none());

        shell.update(cx, |shell, cx| {
            let mut sim = shell.shared.simulation.borrow_mut();
            sim.begin_run(SimulationJobConfig::all());
            sim.push_report(TestReport {
                file: directory.0.join("project/testbench/test_demo.py"),
                name: "demo_passes".to_owned(),
                kind: TestKind::Python,
                status: TestStatus::Passed,
                message: None,
                traceback: None,
                location: None,
                sim_time_ps: 10_000,
                wall_ms: 5,
                waveform: None,
                output: String::new(),
                target_module: None,
                ports: Vec::new(),
                name_map: None,
            });
            sim.run_state = SimulationRunState::Finished {
                summary: "1 passed".to_owned(),
                success: true,
            };
            drop(sim);
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);

        let sim_status = window.find("summary-simulation-status");
        assert_eq!(sim_status.label(), Some("Simulation · 1 passed"));
        window.click("summary-simulation-status", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(shell.read(cx).simulation_panels.len(), 1);
        assert!(window.try_find("simulation-panel").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_loads_previous_build_reports(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let mut session = ProjectSession::open(&project_path).unwrap();
    drop(session.analysis.take_events());
    let board = session.info.board.unwrap();
    let build_directory = project_path.parent().unwrap().join("build");
    fs::create_dir_all(&build_directory).unwrap();
    fs::write(
        build_directory.join("timing_summary_routed.rpt"),
        if board.family() == alchitry_boards::FpgaFamily::Artix7 {
            "WNS(ns): 0.125 TNS(ns): 0.000"
        } else {
            "Worst Slack : 0.125\nTotal Negative Slack : 0.000"
        },
    )
    .unwrap();
    if board.family() == alchitry_boards::FpgaFamily::Artix7 {
        fs::write(
            build_directory.join("utilization_routed.rpt"),
            "+----------------------+--------+-----------+--------+\n| Site Type            | Used   | Available | Util%  |\n+----------------------+--------+-----------+--------+\n| Slice LUTs*          | 26     | 20800     | 0.12   |\n",
        )
        .unwrap();
    } else {
        fs::write(
            build_directory.join("placer.log"),
            "Final Design Statistics\nNumber of LUTs: 26\nNumber of DFFs: 18\nLogicCells: 20800\nDevice Utilization Summary\nLogicCells: 26/20800 (0%)\nPLBs: 2/100\nBRAMs: 0/2\nIOs and GBIOs: 9/20\n",
        )
        .unwrap();
    }

    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.set_session(session, window, cx);
        });
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);

        assert!(
            window
                .find("summary-build-status")
                .label()
                .is_some_and(|label| label.contains("Previous build")),
            "expected the previous build status"
        );
        assert!(
            window
                .find("summary-timing")
                .label()
                .is_some_and(|label| label.contains("Timing met") && label.contains("WNS")),
            "expected the previous timing report details"
        );
        assert!(
            window
                .find("summary-utilization-0")
                .label()
                .is_some_and(|label| label.contains("LUT 26 / 20800 (0.1%)")),
            "expected the previous LUT utilization details"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_severity_label_column_scales_with_font_size(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell) = setup_project_with_diagnostics(cx);
    cx.update_window(window_handle.into(), |_, window, _cx| {
        // The app theme sets the rem size, so the severity label column has to scale:
        // "Warning" must stay on a single line.
        let rem = window.rem_size();
        assert_eq!(rem, px(18.), "expected the app's font size");
        let mut checked = 0;
        let mut index = 0usize;
        while let Some(label) = window.try_find(("summary-problem-label", index)) {
            checked += 1;
            assert!(
                label.bounds().size.height < rem * 1.6,
                "severity label {index} wrapped onto multiple lines: {:?}",
                label.bounds()
            );
            index += 1;
        }
        assert!(checked > 0, "expected summary problem rows to render");
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_tab_overflows_and_scrolls(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let mut top_text = String::from("module alchitry_top (input clk, output led[8]) {\n");
    // Every unused signal produces one warning, so the diagnostic list
    // comfortably overflows the summary panel.
    for index in 0..40 {
        top_text.push_str(&format!("    sig unused_{index}\n"));
    }
    top_text.push_str("    always {\n        led = 8b0\n    }\n}\n");
    fs::write(&top_path, top_text).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
        shell.update(cx, |shell, cx| {
            shell.output_dock_area.update(cx, |area, cx| {
                area.select_panel(summary_id, window, cx);
            });
        });
        window.render_frame(cx);

        // With 40 warnings the rows extend past the visible summary area, so
        // the whole tab must scroll to reach them.
        let region = window.find("project-summary-region").bounds();
        let summary = window.find("project-summary").bounds();
        assert_eq!(summary.top(), region.top());
        assert_eq!(summary.bottom(), region.bottom());
        assert_eq!(summary.left(), region.left());
        assert_eq!(summary.right(), region.right());
        let mut last_row = None;
        let mut index = 0usize;
        while let Some(row) = window.try_find(("summary-problem", index)) {
            last_row = Some(row.bounds());
            index += 1;
        }
        assert!(index >= 40, "expected one row per warning, got {index}");
        let last_row = last_row.unwrap();
        assert!(
            last_row.top() > summary.bottom(),
            "expected the summary tab to overflow: last row={last_row:?}, summary={summary:?}"
        );

        // Scrolling the summary moves both its header and diagnostic rows.
        let build_status = window.find("summary-build-status").bounds();
        let first_row = window
            .try_find(("summary-problem", 0usize))
            .expect("first problem row should render")
            .bounds();
        window.scroll(
            "project-summary",
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-400.))),
            cx,
        );
        window.render_frame(cx);
        let scrolled_build_status = window.find("summary-build-status").bounds();
        let scrolled_first = window
            .try_find(("summary-problem", 0usize))
            .expect("first problem row should still render")
            .bounds();
        assert!(
            scrolled_build_status.top() < build_status.top() - px(100.),
            "expected the summary header to scroll: before={build_status:?}, after={scrolled_build_status:?}"
        );
        assert!(
            scrolled_first.top() < first_row.top() - px(100.),
            "expected the diagnostic rows to scroll: before={first_row:?}, after={scrolled_first:?}"
        );
        let header_scroll = build_status.top() - scrolled_build_status.top();
        let row_scroll = first_row.top() - scrolled_first.top();
        assert!(
            header_scroll >= row_scroll - px(2.) && header_scroll <= row_scroll + px(2.),
            "expected the header and first row to move together: header scroll={header_scroll:?}, row scroll={row_scroll:?}"
        );
        let scrolled_region = window.find("project-summary-region").bounds();
        let scrolled_summary = window.find("project-summary").bounds();
        assert_eq!(scrolled_region.top(), region.top());
        assert_eq!(scrolled_region.bottom(), region.bottom());
        assert_eq!(scrolled_summary.top(), summary.top());
        assert_eq!(scrolled_summary.bottom(), summary.bottom());
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_smooth_scrolls_on_wheel_input(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let mut top_text = String::from("module alchitry_top (input clk, output led[8]) {\n");
    for index in 0..40 {
        top_text.push_str(&format!("    sig unused_{index}\n"));
    }
    top_text.push_str("    always {\n        led = 8b0\n    }\n}\n");
    fs::write(&top_path, top_text).unwrap();

    let (window_handle, shell) = workspace(cx);
    let scroll_handle = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            let summary_id = PanelId::from(shell.read(cx).summary_panel.entity_id());
            shell.update(cx, |shell, cx| {
                shell.output_dock_area.update(cx, |area, cx| {
                    area.select_panel(summary_id, window, cx);
                });
            });
            window.render_frame(cx);
            shell
                .read(cx)
                .summary_panel
                .read(cx)
                .scroll
                .scroll_handle()
                .clone()
        })
        .unwrap();

    let target_y = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let max_y = f64::from(f32::from(scroll_handle.max_offset().y));
            assert!(
                max_y > 100.0,
                "expected project summary to overflow vertically, got max_offset.y={max_y}"
            );
            assert_eq!(scroll_handle.offset().y, px(0.));

            let bounds = window.find("project-summary-region").bounds();
            let line_height = f64::from(f32::from(window.line_height()));
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: bounds.center(),
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);

            let first_y = f64::from(f32::from(scroll_handle.offset().y));
            let target_y = (-3.0 * line_height).clamp(-max_y, 0.0);
            assert!(
                first_y < 0.0 && first_y > target_y + 1.0,
                "project summary: expected smooth partial first step between 0 and {target_y}, got {first_y}"
            );
            target_y
        })
        .unwrap();

    let mut prev_y = f64::from(f32::from(scroll_handle.offset().y));
    let mut saw_intermediate = false;
    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        let current_y = cx
            .update_window(window_handle.into(), |_, window, cx| {
                window.simulate_next_frame(cx);
                window.render_frame(cx);
                f64::from(f32::from(scroll_handle.offset().y))
            })
            .unwrap();
        assert!(
            current_y <= prev_y + 0.01,
            "project summary: scroll moved backwards ({current_y} > {prev_y})"
        );
        if current_y < prev_y - 0.5 && current_y > target_y + 0.5 {
            saw_intermediate = true;
        }
        prev_y = current_y;
        if (current_y - target_y).abs() < 0.3 {
            break;
        }
    }
    assert!(
        saw_intermediate,
        "project summary: expected multiple smooth animation steps"
    );
    assert!(
        (prev_y - target_y).abs() < 0.5,
        "project summary: expected smooth scroll to settle near {target_y}, got {prev_y}"
    );
}

#[gpui_kit::test]
fn output_panel_filters_by_severity_copies_and_clears_while_preserving_raw_log(
    cx: &mut TestAppContext,
) {
    let (window_handle, shell) = workspace(cx);
    let output_editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                *shell.shared.job_output.borrow_mut() = vec![
                    "INFO: starting build".to_owned(),
                    "WARNING: unused signal `tmp`".to_owned(),
                    "INFO: synthesizing design".to_owned(),
                    "ERROR: syntax error in top module".to_owned(),
                ];
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
            let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
            let output_dock = shell.read(cx).output_dock_area.clone();
            output_dock.update(cx, |area, cx| {
                area.select_panel(output_id, window, cx);
            });
            window.render_frame(cx);
            shell.read(cx).output_panel.read(cx).editor.clone()
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            output_editor.read(cx).value().lines().count(),
            4,
            "All filter should display every line"
        );

        // Filter to Warnings+ (preserves full raw job_output).
        window.click("output-filter-warnings", cx);
        window.render_frame(cx);
        let warnings_text = output_editor.read(cx).value().to_string();
        assert_eq!(
            warnings_text,
            "WARNING: unused signal `tmp`\nERROR: syntax error in top module"
        );
        assert_eq!(shell.read(cx).shared.job_output.borrow().len(), 4);

        // Copy Log copies the filtered view to clipboard.
        window.click("output-copy-log", cx);
        window.render_frame(cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(warnings_text)
        );

        // Filter to Errors only.
        window.click("output-filter-errors", cx);
        window.render_frame(cx);
        assert_eq!(
            output_editor.read(cx).value().as_ref(),
            "ERROR: syntax error in top module"
        );

        // Switching back to All restores all 4 lines.
        window.click("output-filter-all", cx);
        window.render_frame(cx);
        assert_eq!(output_editor.read(cx).value().lines().count(), 4);

        // Clear empties both raw job_output and editor view.
        window.click("output-clear-log", cx);
        window.render_frame(cx);
        assert!(shell.read(cx).shared.job_output.borrow().is_empty());
        assert_eq!(output_editor.read(cx).value().as_ref(), "");
    })
    .unwrap();
}

#[gpui_kit::test]
fn output_panel_shows_build_stage_and_jumps_to_clicked_file_line_link(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.simulate_window_resize(window_handle.into(), size(px(1400.), px(900.)));

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
            *shell.shared.job_output.borrow_mut() = vec![
                "Starting Yosys (slang)...".to_owned(),
                "Starting nextpnr-ice40...".to_owned(),
                "ERROR: invalid net in source/alchitry_top.luc:3:5".to_owned(),
            ];
            shell.output_panel.update(cx, |_, cx| cx.notify());
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
        window.render_frame(cx);

        let stage = window.find("output-build-stage-progress");
        assert!(stage.visible());
        assert_eq!(stage.label(), Some("Build stage: Place & Route (running)"));

        let output_panel = shell.read(cx).output_panel.clone();
        let links = output_panel.read(cx).links().to_vec();
        assert_eq!(links.len(), 1, "expected parsed link in build output");
        assert_eq!(links[0].line, 3);
        assert_eq!(links[0].col, Some(5));

        let editor = output_panel.read(cx).editor.clone();
        let bounds = editor
            .read(cx)
            .range_to_bounds(&links[0].range)
            .expect("link span should have laid-out bounds");
        let click_pos = bounds.center();
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: click_pos,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.render_frame(cx);
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: click_pos,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).editor_panels[0].panel.clone();
        let (line, col, _) = panel.read(cx).cursor_status(cx);
        assert_eq!((line, col), (3, 5));
    })
    .unwrap();
}

#[gpui_kit::test]
fn project_summary_filters_problems_and_displays_enriched_timing(cx: &mut TestAppContext) {
    let (_directory, window_handle, shell) = setup_project_with_diagnostics(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let summary = shell.read(cx).summary_panel.clone();
        let total = summary.read(cx).problems().len();
        assert!(total >= 2, "expected both error and warning diagnostics");

        // Filter to Errors only.
        window.click("summary-filter-errors", cx);
        window.render_frame(cx);
        let filtered_errors = summary.read(cx).filtered_problems(cx);
        assert!(!filtered_errors.is_empty());
        assert!(
            filtered_errors
                .iter()
                .all(|problem| problem.severity == alchitry_diagnostics::Severity::Error)
        );
        assert!(window.try_find(("summary-problem", 0usize)).is_some());
        assert!(
            window
                .try_find(("summary-problem", filtered_errors.len()))
                .is_none()
        );

        // Filter to Warnings only.
        window.click("summary-filter-warnings", cx);
        window.render_frame(cx);
        let filtered_warnings = summary.read(cx).filtered_problems(cx);
        assert!(!filtered_warnings.is_empty());
        assert!(
            filtered_warnings
                .iter()
                .all(|problem| problem.severity == alchitry_diagnostics::Severity::Warning)
        );

        // Restore All and filter by text query.
        window.click("summary-filter-all", cx);
        window.render_frame(cx);
        let filter_input = summary.read(cx).filter_input.clone();
        filter_input.update(cx, |input, cx| {
            input.set_value("warn_sig", window, cx);
        });
        window.render_frame(cx);
        let query_matches = summary.read(cx).filtered_problems(cx);
        assert!(!query_matches.is_empty());
        assert!(
            query_matches
                .iter()
                .all(|problem| problem.message.to_ascii_lowercase().contains("warn_sig"))
        );

        // Non-matching query displays the empty filtered state.
        filter_input.update(cx, |input, cx| {
            input.set_value("definitely_no_such_signal_xyz", window, cx);
        });
        window.render_frame(cx);
        assert!(window.find("summary-problems-empty").visible());

        // Enriched timing shows estimated Fmax, failing endpoints, and critical path details.
        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(TimingSummary {
                    constraints_met: false,
                    wns_ns: Some(-1.25),
                    tns_ns: Some(-4.5),
                    period_ns: Some(10.0),
                    fmax_mhz: Some(88.9),
                    failing_endpoints: Some(3),
                    worst_path: Some(alchitry_build::TimingPathSummary {
                        slack_ns: Some(-1.25),
                        source: Some("alu_reg[0]/C".to_owned()),
                        destination: Some("acc_reg[31]/D".to_owned()),
                        data_path_delay_ns: Some(11.05),
                        logic_levels: Some(8),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                utilization: None,
            });
            shell.summary_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);
        let timing_label = window.find("summary-timing").label().unwrap().to_owned();
        assert!(timing_label.contains("Timing not met"), "{timing_label}");
        assert!(timing_label.contains("Fmax 88.9 MHz"), "{timing_label}");
        assert!(
            timing_label.contains("3 failing endpoints"),
            "{timing_label}"
        );
        let path_label = window
            .find("summary-timing-path")
            .label()
            .unwrap()
            .to_owned();
        assert!(
            path_label.contains("alu_reg[0]/C → acc_reg[31]/D")
                && path_label.contains("11.05 ns")
                && path_label.contains("8 logic levels"),
            "unexpected timing path label: {path_label}"
        );
    })
    .unwrap();
}
