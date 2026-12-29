use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};

use alchitry_boards::Board;
use alchitry_build::{
    BuildTimingStrategy, ClockTiming, ModuleTimingHotspot, PostRoutePhysOptOutcome,
    ResolvedEndpointConfidence, ResolvedLucidLocation, TimingCheckMetrics, TimingCheckType,
    TimingDiagnosis, TimingDiagnosisKind, TimingHop, TimingHopKind, TimingPath, TimingReportStage,
    TimingStatus, TimingSummary, TimingToolchain,
};
use alchitry_project::set_project_board;
use gpui_kit::{AppContext as _, TestAppContext, test::TestWindowExt as _};

use crate::{
    services::{
        board_connections::BoardConnections,
        jobs::{JobEvent, JobHandle, LoadTarget},
        settings::{FailedTimingLoadBehavior, SettingsStore},
    },
    workspace::BuildState,
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn settle_fit_dialog(cx: &mut TestAppContext, dialog: gpui_kit::AnyWindowHandle) {
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let fitted_size = cx
        .update_window(dialog, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(dialog, fitted_size);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn status_bar_timing_pill_and_timing_panel_show_marginal_warning_and_vivado_button(
    cx: &mut TestAppContext,
) {
    let (proj_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let dcp_path = proj_dir.0.join("build/routed.dcp");
    fs::create_dir_all(dcp_path.parent().unwrap()).unwrap();
    fs::write(&dcp_path, "dummy-dcp").unwrap();

    let (window_handle, shell) = workspace(cx);
    let mut timing = TimingSummary {
        status: TimingStatus::MetWithWarning,
        constraints_met: true,
        toolchain: TimingToolchain::Vivado,
        report_stage: TimingReportStage::PostRoute,
        post_route_phys_opt: Some(PostRoutePhysOptOutcome {
            ran: true,
            pre_wns_ns: Some(-0.28),
            pre_whs_ns: Some(0.05),
            post_wns_ns: Some(0.11),
            post_whs_ns: Some(0.04),
            closed_timing: true,
        }),
        wns_ns: Some(0.11),
        tns_ns: Some(0.0),
        period_ns: Some(10.0),
        fmax_mhz: Some(101.1),
        setup: Some(TimingCheckMetrics {
            worst_slack_ns: Some(0.11),
            total_negative_slack_ns: Some(0.0),
            failing_endpoints: Some(0),
            total_endpoints: Some(120),
        }),
        hold: Some(TimingCheckMetrics {
            worst_slack_ns: Some(0.04),
            total_negative_slack_ns: Some(0.0),
            failing_endpoints: Some(0),
            total_endpoints: Some(120),
        }),
        clocks: vec![ClockTiming {
            name: "clk".to_owned(),
            period_ns: Some(10.0),
            wns_ns: Some(0.11),
            tns_ns: Some(0.0),
            whs_ns: Some(0.04),
            ths_ns: Some(0.0),
            achieved_mhz: Some(101.1),
            failing_endpoints: Some(0),
            total_endpoints: Some(120),
            constraints_met: true,
        }],
        paths: vec![TimingPath {
            index: 1,
            check_type: TimingCheckType::Setup,
            slack_ns: Some(0.11),
            requirement_ns: Some(10.0),
            launch_clock: Some("clk".to_owned()),
            capture_clock: Some("clk".to_owned()),
            data_path_delay_ns: Some(9.5),
            logic_delay_ns: Some(6.0),
            route_delay_ns: Some(3.5),
            logic_levels: Some(8),
            source: "D_acc_q_reg[0]/C".to_owned(),
            destination: "D_acc_q_reg[31]/D".to_owned(),
            source_lucid: Some(ResolvedLucidLocation {
                display: "alchitry_top.acc.q[0]".to_owned(),
                module: Some("alchitry_top".to_owned()),
                file: Some("source/alchitry_top.luc".to_owned()),
                start: Some(10),
                end: Some(20),
                confidence: ResolvedEndpointConfidence::Exact,
                ..Default::default()
            }),
            destination_lucid: Some(ResolvedLucidLocation {
                display: "alchitry_top.acc.d[31]".to_owned(),
                module: Some("alchitry_top".to_owned()),
                file: Some("source/alchitry_top.luc".to_owned()),
                start: Some(30),
                end: Some(40),
                confidence: ResolvedEndpointConfidence::Exact,
                ..Default::default()
            }),
            hops: vec![TimingHop {
                kind: TimingHopKind::Logic,
                cell_type: Some("CARRY4".to_owned()),
                resource: "acc_carry".to_owned(),
                incr_delay_ns: Some(1.2),
                ..Default::default()
            }],
            diagnoses: vec![TimingDiagnosis {
                kind: TimingDiagnosisKind::LogicBound,
                badge: "Logic-bound".to_owned(),
                message: "Deep combinational logic chain".to_owned(),
                suggestion: "Insert a pipeline register".to_owned(),
            }],
            ..Default::default()
        }],
        module_hotspots: vec![ModuleTimingHotspot {
            instance_path: "alchitry_top".to_owned(),
            module_name: "alchitry_top".to_owned(),
            file: Some("source/alchitry_top.luc".to_owned()),
            failing_paths: 0,
            total_paths: 1,
            worst_slack_ns: Some(0.11),
        }],
        checkpoint_path: Some(dcp_path),
        ..Default::default()
    };
    timing.finalize();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(timing),
                utilization: None,
            });
            shell.notify_panels(cx);
            cx.notify();
        });
        window.render_frame(cx);
        let pill_label = window
            .find("status-bar-timing-pill")
            .label()
            .unwrap()
            .to_owned();
        assert!(pill_label.contains("Marginal"), "{pill_label}");

        // Clicking the status bar timing pill opens TimingPanel.
        window.click("status-bar-timing-pill", cx);
        window.render_frame(cx);
        assert!(window.try_find("timing-analyzer-panel").is_some());
        assert!(window.try_find("timing-marginal-warning-banner").is_some());
        assert!(window.try_find("timing-open-in-vivado").is_some());
        assert!(window.try_find("timing-retry-nextpnr-seed").is_none());

        // Switch through tabs cleanly.
        window.click("timing-tab-paths", cx);
        window.render_frame(cx);
        window.click("timing-highlight-toggle", cx);
        window.render_frame(cx);

        window.click("timing-tab-hotspots", cx);
        window.render_frame(cx);
        window.click("timing-tab-history", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let highlight = cx.update(|cx| shell.read(cx).shared.timing_highlight.borrow().clone());
    assert!(
        highlight.is_some(),
        "toggling editor highlights should populate shared.timing_highlight"
    );
}

#[gpui_kit::test]
fn failed_timing_load_dialog_prompts_remembers_and_respects_settings(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let settings_dir = TestDirectory::new();
    let settings_file: PathBuf = settings_dir.0.join("gui_settings.json");

    type LoadCallLog = Rc<RefCell<Vec<(LoadTarget, async_channel::Sender<JobEvent>)>>>;
    let load_calls: LoadCallLog = Rc::new(RefCell::new(Vec::new()));
    let load_calls_hook = load_calls.clone();

    let (window_handle, shell) = workspace(cx);
    let mut failed_timing = TimingSummary {
        status: TimingStatus::Failed,
        constraints_met: false,
        wns_ns: Some(-1.45),
        tns_ns: Some(-6.20),
        failing_endpoints: Some(4),
        ..Default::default()
    };
    failed_timing.finalize();

    cx.update_window(window_handle.into(), |_, window, cx| {
        BoardConnections::set_boards_for_test(&[Board::Au], cx);
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            shell.test_load_hook = Some(Rc::new(RefCell::new(move |target| {
                let (tx, job) = JobHandle::for_test();
                load_calls_hook.borrow_mut().push((target, tx));
                job
            })));
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(failed_timing),
                utilization: None,
            });
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();

    // 1. Default Ask mode opens FailedTimingDialog; Cancel with Remember checked does NOT persist.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("load-ram", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("failed timing dialog should open");
    settle_fit_dialog(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("failed-timing-message").is_some());
        assert!(window.try_find("failed-timing-details").is_some());
        window.click("failed-timing-remember", cx);
        window.render_frame(cx);
        window.click("failed-timing-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(load_calls.borrow().is_empty());
    assert_eq!(
        cx.update(|cx| shell
            .read(cx)
            .settings_store
            .settings()
            .failed_timing_load_behavior),
        FailedTimingLoadBehavior::Ask
    );

    // 2. Load Anyway + Remember persists FailedTimingLoadBehavior::Load and starts load.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("load-ram", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("failed timing dialog should open again");
    settle_fit_dialog(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("failed-timing-remember", cx);
        window.render_frame(cx);
        window.click("failed-timing-load-anyway", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(load_calls.borrow().len(), 1);
    assert_eq!(
        SettingsStore::load_from(settings_file.clone())
            .settings()
            .failed_timing_load_behavior,
        FailedTimingLoadBehavior::Load
    );

    // Finish the first load job so we can test Block mode.
    load_calls.borrow()[0]
        .1
        .send_blocking(JobEvent::Finished {
            message: "Loaded".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // 3. Block mode prevents loading and opens TimingPanel instead.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, _| {
            shell
                .settings_store
                .set_failed_timing_load_behavior(FailedTimingLoadBehavior::Block)
                .unwrap();
        });
        window.click("load-ram", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(load_calls.borrow().len(), 1, "load should be blocked");
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    assert!(!cx.update(|cx| shell.read(cx).timing_panels.is_empty()));
}

#[gpui_kit::test]
fn settings_persists_timing_preferences_and_vivado_dcp_toggle(cx: &mut TestAppContext) {
    let settings_dir = TestDirectory::new();
    let settings_file = settings_dir.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.execute_command_by_id("app.open_settings", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-vivado", cx);
        window.render_frame(cx);
        window.click("settings-vivado-always-save-dcp", cx);
        window.render_frame(cx);

        window.click("settings-section-timing", cx);
        window.render_frame(cx);
        window.click("settings-failed-timing-block", cx);
        window.click("settings-timing-strategy-high-effort", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert!(reloaded.settings().always_save_vivado_checkpoint);
    assert_eq!(
        reloaded.settings().failed_timing_load_behavior,
        FailedTimingLoadBehavior::Block
    );
    assert_eq!(
        reloaded.settings().build_timing_strategy,
        BuildTimingStrategy::HighEffort
    );
}

#[gpui_kit::test]
fn editor_highlights_track_filtered_selection_ignore_unlocated_hops_and_clear_on_close(
    cx: &mut TestAppContext,
) {
    let (_proj_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let (window_handle, shell) = workspace(cx);

    let mut timing = TimingSummary {
        status: TimingStatus::Failed,
        constraints_met: false,
        toolchain: TimingToolchain::Vivado,
        report_stage: TimingReportStage::PostRoute,
        wns_ns: Some(-1.0),
        paths: vec![
            TimingPath {
                index: 1,
                check_type: TimingCheckType::Setup,
                slack_ns: Some(-1.0),
                source: "D_a_q_reg/C".to_owned(),
                destination: "D_a_q_reg/D".to_owned(),
                source_lucid: Some(ResolvedLucidLocation {
                    display: "a.q".to_owned(),
                    module: Some("alchitry_top".to_owned()),
                    file: Some("source/alchitry_top.luc".to_owned()),
                    start: Some(12),
                    end: Some(15),
                    confidence: ResolvedEndpointConfidence::Exact,
                    ..Default::default()
                }),
                hops: vec![TimingHop {
                    kind: TimingHopKind::Logic,
                    resource: "alu/synth_carry".to_owned(),
                    lucid: Some(ResolvedLucidLocation {
                        display: "alu".to_owned(),
                        module: Some("alu_core".to_owned()),
                        file: Some("source/alu_core.luc".to_owned()),
                        start: None,
                        end: None,
                        confidence: ResolvedEndpointConfidence::ModuleOnly,
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                ..Default::default()
            },
            TimingPath {
                index: 2,
                check_type: TimingCheckType::Hold,
                slack_ns: Some(-0.2),
                source: "D_b_q_reg/C".to_owned(),
                destination: "D_b_q_reg/D".to_owned(),
                source_lucid: Some(ResolvedLucidLocation {
                    display: "b.q".to_owned(),
                    module: Some("alchitry_top".to_owned()),
                    file: Some("source/alchitry_top.luc".to_owned()),
                    start: Some(44),
                    end: Some(47),
                    confidence: ResolvedEndpointConfidence::Exact,
                    ..Default::default()
                }),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    timing.finalize();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(timing),
                utilization: None,
            });
            shell.open_timing_panel(window, cx);
        });
        window.render_frame(cx);
        window.click("timing-tab-paths", cx);
        window.render_frame(cx);
        window.click("timing-highlight-toggle", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // ModuleOnly hop with `start: None` must NOT add a bogus offset-0 line highlight.
    let initial = cx
        .update(|cx| shell.read(cx).shared.timing_highlight.borrow().clone())
        .expect("expected initial highlight");
    assert_eq!(initial.path_index, 1);
    assert_eq!(initial.entries.len(), 1);
    assert_eq!(initial.entries[0].offset, 12);

    // Filtering to Hold paths must update the editor highlight to Path #2 (the visible path).
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("timing-filter-hold", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let after_filter = cx
        .update(|cx| shell.read(cx).shared.timing_highlight.borrow().clone())
        .expect("expected highlight after filter");
    assert_eq!(after_filter.path_index, 2);

    // Closing TimingPanel must clear `shared.timing_highlight` so stale line bands disappear.
    let panel_entity_id = cx.update(|cx| shell.read(cx).timing_panels[0].entity_id());
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.close_timing_panel(panel_entity_id, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(
        cx.update(|cx| shell.read(cx).shared.timing_highlight.borrow().is_none()),
        "closing TimingPanel must clear shared.timing_highlight"
    );
}

#[gpui_kit::test]
fn unconstrained_combinational_build_does_not_trigger_failed_timing_load_dialog(
    cx: &mut TestAppContext,
) {
    let (_proj_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let load_count = Rc::new(RefCell::new(0usize));
    let load_count_hook = load_count.clone();

    let (window_handle, shell) = workspace(cx);
    let mut unconstrained = TimingSummary {
        status: TimingStatus::Unknown,
        constraints_met: false,
        toolchain: TimingToolchain::NextpnrXilinx,
        report_stage: TimingReportStage::PostRoute,
        paths: vec![TimingPath {
            index: 1,
            source: "btn.O".to_owned(),
            destination: "led.I".to_owned(),
            data_path_delay_ns: Some(2.1),
            ..Default::default()
        }],
        ..Default::default()
    };
    unconstrained.finalize();

    cx.update_window(window_handle.into(), |_, window, cx| {
        BoardConnections::set_boards_for_test(&[Board::Au], cx);
        shell.update(cx, |shell, cx| {
            shell.test_load_hook = Some(Rc::new(RefCell::new(move |_| {
                *load_count_hook.borrow_mut() += 1;
                let (tx, job) = JobHandle::for_test();
                let _ = tx.try_send(JobEvent::Finished {
                    message: "Loaded".to_owned(),
                    success: true,
                });
                job
            })));
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(unconstrained),
                utilization: None,
            });
            shell.summary_panel.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
        window.render_frame(cx);
        let summary_label = window
            .find("summary-timing")
            .label()
            .expect("summary-timing label")
            .to_owned();
        assert!(
            summary_label.contains("Timing unconstrained"),
            "expected 'Timing unconstrained' in ProjectSummaryPanel, got: {summary_label}"
        );
        let pill_label = window
            .find("status-bar-timing-pill")
            .label()
            .expect("status-bar-timing-pill label")
            .to_owned();
        assert!(
            pill_label.contains("Unconstrained"),
            "expected 'Unconstrained' in status bar pill, got: {pill_label}"
        );
        window.click("load-ram", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| shell.read(cx).dialog_window),
        None,
        "unconstrained combinational build must not open FailedTimingDialog"
    );
    assert_eq!(*load_count.borrow(), 1);
}

#[gpui_kit::test]
fn timing_panel_toggles_clock_relationships_and_applies_cdc_quick_fix(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let (window_handle, shell) = workspace(cx);

    let mut summary = TimingSummary {
        status: TimingStatus::Failed,
        constraints_met: false,
        toolchain: TimingToolchain::Vivado,
        report_stage: TimingReportStage::PostRoute,
        wns_ns: Some(-3.4),
        clocks: vec![
            alchitry_build::ClockTiming {
                name: "clk_clk".to_owned(),
                period_ns: Some(10.0),
                wns_ns: Some(2.0),
                ..Default::default()
            },
            alchitry_build::ClockTiming {
                name: "clk_ft_clk".to_owned(),
                period_ns: Some(10.0),
                wns_ns: Some(-3.4),
                ..Default::default()
            },
        ],
        paths: vec![TimingPath {
            index: 1,
            check_type: TimingCheckType::Setup,
            slack_ns: Some(-3.4),
            launch_clock: Some("clk_clk".to_owned()),
            capture_clock: Some("clk_ft_clk".to_owned()),
            source: "D_a_q_reg/C".to_owned(),
            destination: "D_b_q_reg/D".to_owned(),
            ..Default::default()
        }],
        ..Default::default()
    };
    summary.finalize();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(summary),
                utilization: None,
            });
            shell.open_timing_panel(window, cx);
        });
        window.render_frame(cx);
        let badge_before = window
            .find("timing-clock-rel-badge-0")
            .label()
            .expect("clock relationship badge")
            .to_owned();
        assert_eq!(badge_before, "Timed");

        // Click Async in the Clock Relationships selector.
        window.click("timing-clock-rel-async-0", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let badge_after = window
            .find("timing-clock-rel-badge-0")
            .label()
            .expect("clock relationship badge after toggle")
            .to_owned();
        assert_eq!(badge_after, "Asynchronous");

        // Verify the project's writable ACF file now contains `clock_group async`.
        let has_clock_group = shell.read(cx).shared.documents.borrow().iter().any(|doc| {
            doc.language == alchitry_project::Language::Acf
                && !doc.read_only
                && doc.text.contains("clock_group async")
        });
        assert!(has_clock_group, "expected clock_group async written to ACF");

        // Switch back to Timed.
        window.click("timing-clock-rel-timed-0", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let badge_restored = window
            .find("timing-clock-rel-badge-0")
            .label()
            .expect("clock relationship badge after restore")
            .to_owned();
        assert_eq!(badge_restored, "Timed");
    })
    .unwrap();
}
