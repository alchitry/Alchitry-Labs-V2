use std::fs;

use alchitry_project::{NewFileKind, create_project_file};
use alchitry_sim::{Layout, PortShape, TestKind, TestReport, TestStatus};
use gpui_kit::{
    AppContext, Focusable, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::simulation::SignalScopeFilter,
    services::jobs::{JobEvent, JobHandle, SimulationJobConfig},
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn write_sample_vcd(dir: &TestDirectory, name: &str) -> std::path::PathBuf {
    let path = dir.0.join(name);
    fs::write(
        &path,
        r#"$timescale 1ns $end
$scope module TOP $end
$scope module counter $end
$var wire 1 ! clk $end
$var wire 1 " rst $end
$var wire 4 # value $end
$var wire 4 $ D_ctr_q $end
$var wire 4 % D_ctr_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
1"
b0000 #
b0000 $
b0001 %
#5
1!
#10
0!
0"
b0001 #
b0001 $
b0010 %
#15
1!
#20
0!
b0010 #
b0010 $
b0011 %
#25
1!
#30
0!
"#,
    )
    .unwrap();
    path
}

#[gpui_kit::test]
fn simulate_toolbar_button_is_visible_and_simulation_panel_renders_results(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    let wave_dir = TestDirectory::new();
    let py_vcd = write_sample_vcd(&wave_dir, "counts_and_wraps.vcd");
    let sv_vcd = write_sample_vcd(&wave_dir, "counter_tb.vcd");
    let py_file = project_path
        .parent()
        .unwrap()
        .join("testbench/test_counter.py");
    let sv_file = project_path
        .parent()
        .unwrap()
        .join("testbench/counter_tb.sv");

    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();

    let has_simulate_btn = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            window.try_find("run-simulation").is_some()
        })
        .unwrap();
    assert!(has_simulate_btn);

    // Start a simulated job and open the SimulationPanel center tab.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell
                .shared
                .simulation
                .borrow_mut()
                .begin_run(SimulationJobConfig::all());
            shell.open_simulation_panel(window, cx);
            shell.active_job_is_simulation = true;
            shell.launch_job(job, "Running simulations", window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("simulation-panel").is_some());
        assert!(window.try_find("sim-status-summary").is_some());
    })
    .unwrap();

    // Stream a passing Python test report and a failing SystemVerilog test report.
    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: py_file,
            name: "counts_and_wraps".to_owned(),
            kind: TestKind::Python,
            status: TestStatus::Passed,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 30_000,
            wall_ms: 14,
            waveform: Some(py_vcd),
            output: "     0.00ns INFO     running counts_and_wraps\n    20.00ns INFO     value = 2\n    30.00ns INFO     counts_and_wraps passed\n".to_owned(),
            target_module: Some("counter".to_owned()),
            ports: vec![
                PortShape {
                    lucid_name: "clk".to_owned(),
                    sv_name: "clk".to_owned(),
                    direction: "input".to_owned(),
                    signed: false,
                    bits: 1,
                    layout: Layout::Bits,
                },
                PortShape {
                    lucid_name: "rst".to_owned(),
                    sv_name: "rst".to_owned(),
                    direction: "input".to_owned(),
                    signed: false,
                    bits: 1,
                    layout: Layout::Bits,
                },
                PortShape {
                    lucid_name: "value".to_owned(),
                    sv_name: "value".to_owned(),
                    direction: "output".to_owned(),
                    signed: false,
                    bits: 4,
                    layout: Layout::Bits,
                },
            ],
            name_map: None,
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: sv_file,
            name: "counter_tb".to_owned(),
            kind: TestKind::SystemVerilog,
            status: TestStatus::Failed,
            message: Some("ERROR: expected 3, got 2".to_owned()),
            traceback: None,
            location: None,
            sim_time_ps: 20_000,
            wall_ms: 9,
            waveform: Some(sv_vcd),
            output: "ERROR: expected 3, got 2\ncounter_tb.sv:22: $finish called at 20000 (1ps)\n"
                .to_owned(),
            target_module: Some("counter_tb".to_owned()),
            ports: Vec::new(),
            name_map: None,
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "1 passed, 1 failed, 0 errored, 0 skipped".to_owned(),
            success: false,
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Multi-test run shows the test list and auto-selects the failing test.
        assert!(window.try_find("sim-test-list").is_some());
        assert!(window.try_find("sim-failure-banner").is_some());
        assert!(window.try_find("sim-signal-list-pane").is_some());
        assert!(window.try_find("sim-console-section").is_some());
        assert!(window.try_find("sim-cursor-readout").is_some());
        assert!(window.try_find("summary-simulation-status").is_some());

        // Switch to the first (passing Python) test and expand internal signals.
        let panel = shell.read(cx).simulation_panels[0].clone();
        panel.update(cx, |panel, cx| panel.select_test(0, cx));
        window.render_frame(cx);
        assert!(window.try_find("sim-failure-banner").is_none());

        window.click("sim-scope-internal", cx);
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.scope_filter,
            SignalScopeFilter::WithInternal
        );

        // Clicking a timestamped console line (`20.00ns`) jumps the waveform cursor to 20 ns.
        let console_editor = panel.read(cx).console_editor.clone();
        let line1_offset = console_editor
            .read(cx)
            .value()
            .find("20.00ns")
            .expect("expected 20.00ns in console output");
        let line1_bounds = console_editor
            .read(cx)
            .range_to_bounds(&(line1_offset..line1_offset + 1))
            .expect("expected laid-out bounds for second console line");
        let click_pos = line1_bounds.center();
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
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(20_000)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_displays_testbench_run_bar_only_for_testbench_files(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let created = create_project_file(
        &project_path,
        "testbench/test_demo.py",
        NewFileKind::PythonTest,
        "import cocotb\n\n@cocotb.test()\nasync def first_case(dut):\n    pass\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        // Normal Lucid source file should not show the testbench run bar.
        assert!(window.try_find("editor-testbench-bar").is_none());

        // Open the Python testbench file -> testbench run bar should appear.
        let tb_id = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .iter()
            .find(|doc| doc.path == created)
            .map(|doc| doc.id)
            .expect("testbench document loaded");
        shell.update(cx, |shell, cx| {
            shell.open_file(tb_id, window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("editor-testbench-bar").is_some());
        assert!(window.try_find("editor-run-testbench-file").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn simulation_console_scrolls_horizontally_and_toggles_line_wrap_via_context_menu(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    let wave_dir = TestDirectory::new();
    let vcd = write_sample_vcd(&wave_dir, "long_log.vcd");
    let py_file = project_path
        .parent()
        .unwrap()
        .join("testbench/test_long.py");
    let long_line = format!("    20.00ns INFO     {}", "wide_console_segment_".repeat(16));

    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell
                .shared
                .simulation
                .borrow_mut()
                .begin_run(SimulationJobConfig::all());
            shell.open_simulation_panel(window, cx);
            shell.active_job_is_simulation = true;
            shell.launch_job(job, "Running simulations", window, cx);
        });
    })
    .unwrap();

    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: py_file,
            name: "long_output_case".to_owned(),
            kind: TestKind::Python,
            status: TestStatus::Passed,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 30_000,
            wall_ms: 5,
            waveform: Some(vcd),
            output: long_line,
            target_module: Some("counter".to_owned()),
            ports: Vec::new(),
            name_map: None,
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "1 passed, 0 failed, 0 errored, 0 skipped".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    let wraps = |editor: &gpui_kit::Entity<gpui_kit::component::input::EditorState>,
                 end: usize,
                 cx: &mut gpui_kit::App| {
        let state = editor.read(cx);
        let start = state.range_to_bounds(&(0..1)).unwrap();
        let last = state.range_to_bounds(&(end - 1..end));
        last.is_none_or(|last| last.top() > start.top() + gpui_kit::px(1.))
    };

    let (panel, console_editor, line_end) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let panel = shell.read(cx).simulation_panels[0].clone();
            let console_editor = panel.read(cx).console_editor.clone();
            let line_end = console_editor.read(cx).value().len();
            assert!(!shell.read(cx).shared.simulation.borrow().console_line_wrap);
            assert!(
                !wraps(&console_editor, line_end, cx),
                "expected long console line to stay unwrapped by default"
            );

            // Horizontally scroll the console output when line wrap is disabled.
            window.scroll(
                "sim-console-body",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                    gpui_kit::px(-120.0),
                    gpui_kit::px(0.0),
                )),
                cx,
            );
            window.render_frame(cx);
            assert!(
                console_editor.read(cx).scroll_offset().x < gpui_kit::px(0.0),
                "expected console editor to scroll horizontally, got {:?}",
                console_editor.read(cx).scroll_offset()
            );

            // Select a slice of text and copy it to the clipboard via Ctrl/Cmd+C.
            window.focus(&console_editor.focus_handle(cx), cx);
            console_editor.update(cx, |state, cx| {
                let start = state.value().find("wide_console_segment_").unwrap();
                state.set_selected_range(start..(start + "wide_console_segment_".len()), cx);
            });
            window.render_frame(cx);
            window.press("secondary-c", cx);
            assert_eq!(
                cx.read_from_clipboard().and_then(|item| item.text()),
                Some("wide_console_segment_".to_owned()),
                "expected selected console text to be copied to clipboard"
            );

            // Open right-click context menu on the console editor.
            let editor_id = ("input", console_editor.entity_id());
            window.right_click(editor_id, cx);
            (panel, console_editor, line_end)
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Copy").is_some());
        assert!(window.try_find_by_label("Select All").is_some());
        let wrap_item = window.find_by_label("Wrap Lines");
        window.click(wrap_item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("popup-menu").is_none());
        assert!(shell.read(cx).shared.simulation.borrow().console_line_wrap);
        assert!(
            wraps(&console_editor, line_end, cx),
            "expected console line to wrap when Wrap Lines is enabled"
        );
        assert_eq!(
            console_editor.read(cx).scroll_offset().x,
            gpui_kit::px(0.0),
            "expected horizontal scroll offset to reset when wrap is enabled"
        );

        // Toggle Wrap Lines back off via the right-click context menu.
        let editor_id = ("input", console_editor.entity_id());
        window.right_click(editor_id, cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let wrap_item = window.find_by_label("Wrap Lines");
        window.click(wrap_item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("popup-menu").is_none());
        assert!(!shell.read(cx).shared.simulation.borrow().console_line_wrap);
        assert!(
            !wraps(&console_editor, line_end, cx),
            "expected console line to unwrap again after disabling Wrap Lines"
        );
        let _ = panel;
    })
    .unwrap();
}

#[gpui_kit::test]
fn simulation_panel_run_all_rerun_and_cancel_do_not_double_lease(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            let mut sim = shell.shared.simulation.borrow_mut();
            sim.last_config = Some(SimulationJobConfig::all());
            drop(sim);
            shell.open_simulation_panel(window, cx);
        });
        window.render_frame(cx);

        // Clicking Re-run inside SimulationPanel must defer shell update so WorkspaceShell::notify_panels
        // does not panic with a double lease on SimulationPanel.
        window.click("sim-panel-rerun", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        if window.try_find("sim-panel-cancel").is_some() {
            window.click("sim-panel-cancel", cx);
        }
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        if window.try_find("sim-panel-run-all").is_some() {
            window.click("sim-panel-run-all", cx);
        }
    })
    .unwrap();
    cx.run_until_parked();

    // Cleanly cancel any spawned simulation job so the test exits promptly.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| shell.cancel_job(cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
}
