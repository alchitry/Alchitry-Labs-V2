use std::{cell::RefCell, fs, path::PathBuf, rc::Rc, time::Duration};

use alchitry_boards::{Board, ConverterVersion};
use alchitry_project::{NewFileKind, create_project_file};
use alchitry_sim::{
    BitRef, BoardBinding, BoardSnapshot, CaptureLimit, CaptureProgress, IoBinding, IoSnapshot,
    Layout, PortShape, SimCommand, TestKind, TestReport, TestStatus, UartBinding, WaveformCapture,
};
use gpui_kit::{
    AppContext, Entity, Focusable, TestAppContext, WindowHandle,
    base::Root,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::{
        board_simulation::{BoardSimulationPanel, geometry::fit_board_rect},
        simulation::SignalScopeFilter,
    },
    services::jobs::{JobEvent, JobHandle, SimulationJobConfig},
    workspace::WorkspaceShell,
};

use super::support::{
    TestDirectory, fast_click, fast_input, fast_press, open_project_for_ui_test, project, workspace,
};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn write_sample_vcd(dir: &TestDirectory, name: &str) -> PathBuf {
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

fn stream_two_test_simulation_run(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
) {
    let (directory, project_path) = project();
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
        window.render_frame(cx);
    })
    .unwrap();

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

    (directory, wave_dir, window_handle, shell)
}

fn au_v2_io_binding() -> BoardBinding {
    BoardBinding {
        board: Some(Board::AuV2T35),
        top_module: "alchitry_top".to_owned(),
        sv_top_module: "alchitry_top".to_owned(),
        ports: Vec::new(),
        clock: "clk".to_owned(),
        reset: Some(("rst_n".to_owned(), true)),
        leds: Default::default(),
        io: Some(IoBinding {
            version: ConverterVersion::V2,
            ..Default::default()
        }),
        uart: None,
    }
}

fn running_io_snapshot() -> BoardSnapshot {
    BoardSnapshot {
        running: true,
        rate_hz: 1_000.0,
        total_cycles: 500,
        leds: [1.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, f32::NAN],
        io: Some(IoSnapshot {
            leds: [[1.0; 8], [0.5; 8], [0.0; 8]],
            segments: [[0.25; 8]; 4],
        }),
        uart_rx_bytes: Vec::new(),
        active_capture: None,
        last_capture: None,
        crashed: None,
    }
}

fn mount_board_sim_panel(
    cx: &mut TestAppContext,
    binding: BoardBinding,
    snapshot: BoardSnapshot,
) -> (
    TestDirectory,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Entity<BoardSimulationPanel>,
) {
    let (directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            let weak_shell = shell.downgrade();
            let panel = cx.new(|cx| {
                BoardSimulationPanel::for_test(binding, snapshot, weak_shell, window, cx)
            });
            shell.update(cx, |shell, cx| {
                shell.attach_board_simulation_panel(panel.clone(), window, cx);
            });
            window.render_frame(cx);
            panel
        })
        .unwrap();
    (directory, window_handle, shell, panel)
}

#[gpui_kit::test]
fn simulation_panel_streams_reports_auto_selects_failure_and_switches_tests(
    cx: &mut TestAppContext,
) {
    let (_directory, _wave_dir, window_handle, shell) = stream_two_test_simulation_run(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("run-simulation").is_some());
        assert!(window.try_find("simulation-panel").is_some());
        assert!(window.try_find("sim-status-summary").is_some());

        // Multi-test run shows the test list and auto-selects the failing test.
        assert!(window.try_find("sim-test-list").is_some());
        assert!(window.try_find("sim-failure-banner").is_some());
        assert!(window.try_find("sim-signal-list-pane").is_some());
        assert!(window.try_find("sim-console-section").is_some());
        assert!(window.try_find("sim-cursor-readout").is_some());
        assert!(window.try_find("summary-simulation-status").is_some());

        // Switch to the first (passing Python) test and verify failure banner clears.
        let panel = shell.read(cx).simulation_panels[0].clone();
        panel.update(cx, |panel, cx| panel.select_test(0, cx));
        window.render_frame(cx);
        assert!(window.try_find("sim-failure-banner").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn simulation_panel_scope_filter_and_console_timestamp_jump_cursor(cx: &mut TestAppContext) {
    let (_directory, _wave_dir, window_handle, shell) = stream_two_test_simulation_run(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).simulation_panels[0].clone();
        panel.update(cx, |panel, cx| panel.select_test(0, cx));
        window.render_frame(cx);

        fast_click(window, "sim-scope-internal", cx);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .simulation
                .borrow()
                .viewport
                .scope_filter,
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
    let created_py = create_project_file(
        &project_path,
        "testbench/test_demo.py",
        NewFileKind::PythonTest,
        "import cocotb\n\n@cocotb.test()\nasync def first_case(dut):\n    pass\n",
    )
    .unwrap();
    let created_sv = create_project_file(
        &project_path,
        "testbench/demo_tb.sv",
        NewFileKind::SystemVerilogTest,
        "`timescale 1ns/1ps\nmodule demo_tb; initial $finish; endmodule\n",
    )
    .unwrap();
    let created_v = create_project_file(
        &project_path,
        "testbench/legacy_tb.v",
        NewFileKind::SystemVerilogTest,
        "`timescale 1ns/1ps\nmodule legacy_tb; initial $finish; endmodule\n",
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

        // Open Python, SystemVerilog, and Verilog testbench files -> testbench run bar should appear for each.
        for created in [&created_py, &created_sv, &created_v] {
            let tb_id = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == *created)
                .map(|doc| doc.id)
                .expect("testbench document loaded");
            shell.update(cx, |shell, cx| {
                shell.open_file(tb_id, window, cx);
            });
            window.render_frame(cx);
            assert!(
                window.try_find("editor-testbench-bar").is_some(),
                "missing testbench bar for {}",
                created.display()
            );
            assert!(
                window.try_find("editor-run-testbench-file").is_some(),
                "missing run button for {}",
                created.display()
            );
        }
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
    let long_line = format!(
        "    20.00ns INFO     {}",
        "wide_console_segment_".repeat(16)
    );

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
            fast_press(window, "secondary-c", cx);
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

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Copy").is_some());
            assert!(window.try_find_by_label("Select All").is_some());
            let wrap_item = window.find_by_label("Wrap Lines");
            fast_click(window, wrap_item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        // Native OS context menus (AppKit NSMenu / Win32 TrackPopupMenuEx) are
        // skipped in headless TestWindow without a real OS window handle, so
        // dispatch the menu item's action directly.
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.focus(&console_editor.focus_handle(cx), cx);
            window.dispatch_action(
                Box::new(crate::panels::simulation::SimToggleConsoleLineWrap),
                cx,
            );
        })
        .unwrap();
    }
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
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let editor_id = ("input", console_editor.entity_id());
            window.right_click(editor_id, cx);
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            window.focus(&console_editor.focus_handle(cx), cx);
            window.dispatch_action(
                Box::new(crate::panels::simulation::SimToggleConsoleLineWrap),
                cx,
            );
        }
    })
    .unwrap();
    cx.run_until_parked();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let wrap_item = window.find_by_label("Wrap Lines");
            fast_click(window, wrap_item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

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
    let sim_senders: Rc<RefCell<Vec<async_channel::Sender<JobEvent>>>> =
        Rc::new(RefCell::new(Vec::new()));
    let sim_senders_hook = sim_senders.clone();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.test_simulation_hook = Some(Rc::new(RefCell::new(move |_| {
                let (tx, job) = JobHandle::for_test();
                sim_senders_hook.borrow_mut().push(tx);
                job
            })));
            open_project_for_ui_test(shell, project_path, window, cx);
            let mut sim = shell.shared.simulation.borrow_mut();
            sim.last_config = Some(SimulationJobConfig::all());
            drop(sim);
            shell.open_simulation_panel(window, cx);
        });
        window.render_frame(cx);

        // Clicking Re-run inside SimulationPanel must defer shell update so WorkspaceShell::notify_panels
        // does not panic with a double lease on SimulationPanel.
        fast_click(window, "sim-panel-rerun", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(sim_senders.borrow().len(), 1);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sim-panel-cancel").is_some());
        fast_click(window, "sim-panel-cancel", cx);
    })
    .unwrap();
    // Complete the cancelled job so the panel returns to idle before clicking Run All.
    sim_senders.borrow()[0]
        .send_blocking(JobEvent::Cancelled)
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sim-panel-run-all").is_some());
        fast_click(window, "sim-panel-run-all", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(sim_senders.borrow().len(), 2);

    // Cleanly cancel the second stubbed simulation job.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| shell.cancel_job(cx));
        window.render_frame(cx);
    })
    .unwrap();
    sim_senders.borrow()[1]
        .send_blocking(JobEvent::Cancelled)
        .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn interactive_simulator_mounts_board_and_rasterizes_main_and_io_svgs(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell, panel) =
        mount_board_sim_panel(cx, au_v2_io_binding(), running_io_snapshot());

    cx.update_window(window_handle.into(), |_, window, cx| {
        let run_tb = window.find("run-simulation").bounds();
        let interactive_btn = window.find("interactive-simulation").bounds();
        assert!(
            interactive_btn.left() >= run_tb.right() - gpui_kit::px(1.0),
            "expected interactive simulator icon immediately after Run Testbenches"
        );

        assert!(window.try_find("board-simulation-panel").is_some());
        assert!(window.try_find("board-sim-controller-bar").is_some());
        assert!(window.try_find("board-sim-stage").is_some());
        assert!(window.try_find("board-sim-rate-readout").is_some());
        assert!(window.try_find("board-sim-board-badge").is_none());
        assert!(window.try_find("board-sim-cycle-readout").is_none());
        assert!(window.try_find("board-sim-step-1").is_none());
        assert_eq!(
            panel.read(cx).visual_spec().asset_path,
            "alchitry/boards/au_v2.svg"
        );
        assert_eq!(
            panel.read(cx).visual_spec().io_spec.asset_path,
            "alchitry/boards/io_v2.svg"
        );
        assert!(panel.read(cx).has_io_board());
    })
    .unwrap();

    // Wait for async SVG loading & initial background rasterization to complete.
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let main_size = panel.read(cx).main_svg_layer().current_device_size();
        let io_size = panel.read(cx).io_svg_layer().current_device_size();
        assert!(
            main_size.is_some(),
            "expected main board SVG to finish background rasterization"
        );
        assert_eq!(
            main_size, io_size,
            "stacked Io V2 SVG should rasterize at the exact same device-pixel size as the main board"
        );
        assert!(panel.read(cx).main_svg_layer().generation() >= 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_dispatches_reset_button_dip_and_transport_commands(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, _shell, panel) =
        mount_board_sim_panel(cx, au_v2_io_binding(), running_io_snapshot());
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Compute screen coordinates of Reset button, Io button 0 (Up), and Io DIP[0][0].
        let stage_bounds = window.find("board-sim-stage").bounds();
        let spec = panel.read(cx).visual_spec();
        let board_bounds = fit_board_rect(stage_bounds, spec.view_width, spec.view_height, 16.0);
        let sx = f32::from(board_bounds.size.width) / spec.view_width;
        let sy = f32::from(board_bounds.size.height) / spec.view_height;
        let to_screen = |x: f32, y: f32| {
            gpui_kit::point(
                board_bounds.origin.x + gpui_kit::px(x * sx),
                board_bounds.origin.y + gpui_kit::px(y * sy),
            )
        };

        // Press and release Reset button.
        let reset_pos = to_screen(spec.reset_button.press_cx, spec.reset_button.press_cy);
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: reset_pos,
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
                position: reset_pos,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);

        // Press and release Io button 0 (Up).
        let io_btn_pos = to_screen(
            spec.io_spec.buttons[0].press_cx,
            spec.io_spec.buttons[0].press_cy,
        );
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: io_btn_pos,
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
                position: io_btn_pos,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);

        // Toggle Io DIP[0][0] on then off.
        let dip = spec.io_spec.dips[0][0];
        let dip_pos = to_screen(dip.x + dip.width * 0.5, dip.y + dip.height * 0.5);
        for _ in 0..2 {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
                    button: gpui_kit::MouseButton::Left,
                    position: dip_pos,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseUpEvent {
                    button: gpui_kit::MouseButton::Left,
                    position: dip_pos,
                    modifiers: Default::default(),
                    click_count: 1,
                }),
                cx,
            );
            window.render_frame(cx);
        }

        // Pause -> overlay appears; Resume -> overlay disappears; Restart -> sends Restart.
        fast_click(window, "board-sim-pause", cx);
        assert!(!panel.read(cx).is_running());
        assert!(window.try_find("board-sim-paused-overlay").is_some());

        fast_click(window, "board-sim-play", cx);
        assert!(panel.read(cx).is_running());
        assert!(window.try_find("board-sim-paused-overlay").is_none());

        fast_click(window, "board-sim-restart", cx);

        let commands = panel.read(cx).sent_commands.borrow().clone();
        assert_eq!(
            commands,
            vec![
                SimCommand::Reset(true),
                SimCommand::Reset(false),
                SimCommand::Button(0, true),
                SimCommand::Button(0, false),
                SimCommand::Dip(0, 0, true),
                SimCommand::Dip(0, 0, false),
                SimCommand::Pause,
                SimCommand::Resume,
                SimCommand::Restart,
            ]
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_renders_non_io_board_without_io_overlay(cx: &mut TestAppContext) {
    let binding = BoardBinding {
        board: Some(Board::CuV2),
        top_module: "alchitry_top".to_owned(),
        sv_top_module: "alchitry_top".to_owned(),
        ports: Vec::new(),
        clock: "clk".to_owned(),
        reset: Some(("rst_n".to_owned(), true)),
        leds: Default::default(),
        io: None,
        uart: None,
    };
    let snapshot = BoardSnapshot {
        running: true,
        rate_hz: 1_000.0,
        total_cycles: 100,
        leds: [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        io: None,
        uart_rx_bytes: Vec::new(),
        active_capture: None,
        last_capture: None,
        crashed: None,
    };

    let (_directory, window_handle, _shell, panel) = mount_board_sim_panel(cx, binding, snapshot);
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!panel.read(cx).has_io_board());
        assert_eq!(
            panel.read(cx).visual_spec().asset_path,
            "alchitry/boards/cu_v2.svg"
        );
        assert!(
            panel
                .read(cx)
                .main_svg_layer()
                .current_device_size()
                .is_some(),
            "expected main Cu V2 board SVG to rasterize"
        );
        assert!(
            panel
                .read(cx)
                .io_svg_layer()
                .current_device_size()
                .is_none(),
            "Io overlay SVG must not rasterize when no Io element is attached"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_displays_crashed_overlay_and_recovers_on_restart(cx: &mut TestAppContext) {
    let crashed_snapshot = BoardSnapshot {
        running: false,
        rate_hz: 0.0,
        total_cycles: 42,
        leds: [0.0; 8],
        io: None,
        uart_rx_bytes: Vec::new(),
        active_capture: None,
        last_capture: None,
        crashed: Some("Simulation worker exited unexpectedly".to_owned()),
    };

    let (_directory, window_handle, _shell, panel) =
        mount_board_sim_panel(cx, au_v2_io_binding(), crashed_snapshot);

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(!panel.read(cx).is_running());
        assert!(window.try_find("board-sim-crashed-overlay").is_some());
        assert!(window.try_find("board-sim-paused-overlay").is_none());
        assert!(window.try_find("board-sim-rate-readout").is_none());
        assert_eq!(window.find("board-sim-play").disabled(), Some(true));

        fast_click(window, "board-sim-crash-restart", cx);

        assert!(panel.read(cx).is_running());
        assert!(window.try_find("board-sim-crashed-overlay").is_none());
        assert_eq!(
            *panel.read(cx).sent_commands.borrow(),
            vec![SimCommand::Restart]
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_clock_rate_input_dispatches_set_rate_and_validates(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, _shell, panel) =
        mount_board_sim_panel(cx, au_v2_io_binding(), running_io_snapshot());

    // Enter a new valid clock rate (25000 Hz) and verify SetRate is dispatched.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(window.try_find("board-sim-rate-input").is_some());
        fast_click(window, "board-sim-rate-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "25000", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            panel.read(cx).sent_commands.borrow().last(),
            Some(&SimCommand::SetRate(25_000))
        );
        assert_ne!(window.find("board-sim-restart").disabled(), Some(true));

        // Enter an invalid rate ("0") and verify restart button becomes disabled without sending SetRate(0).
        fast_click(window, "board-sim-rate-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "0", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("board-sim-restart").disabled(), Some(true));
        assert!(
            !panel
                .read(cx)
                .sent_commands
                .borrow()
                .contains(&SimCommand::SetRate(0))
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn testbench_and_simulation_toolbars_share_padding_and_height(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let created_py = create_project_file(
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
        let tb_id = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .iter()
            .find(|doc| doc.path == created_py)
            .map(|doc| doc.id)
            .expect("testbench document loaded");
        shell.update(cx, |shell, cx| {
            shell.open_file(tb_id, window, cx);
        });
        window.render_frame(cx);

        let tb_bar = window.find("editor-testbench-bar").bounds();
        let tb_btn = window.find("editor-run-testbench-file").bounds();

        shell.update(cx, |shell, cx| {
            shell.open_simulation_panel(window, cx);
        });
        window.render_frame(cx);

        let sim_bar = window.find("simulation-header").bounds();
        let sim_btn = window.find("sim-panel-run-all").bounds();

        let tb_pad_top = tb_btn.top() - tb_bar.top();
        let sim_pad_top = sim_btn.top() - sim_bar.top();
        let tb_pad_left = tb_btn.left() - tb_bar.left();
        let sim_pad_left = sim_btn.left() - sim_bar.left();

        assert!(
            (tb_bar.size.height - sim_bar.size.height).abs() <= gpui_kit::px(1.0),
            "expected matching toolbar height: testbench={tb_bar:?}, simulation={sim_bar:?}"
        );
        assert!(
            (tb_pad_top - sim_pad_top).abs() <= gpui_kit::px(1.0),
            "expected matching top padding: testbench={tb_pad_top:?}, simulation={sim_pad_top:?}"
        );
        assert!(
            (tb_pad_left - sim_pad_left).abs() <= gpui_kit::px(1.0),
            "expected matching left padding: testbench={tb_pad_left:?}, simulation={sim_pad_left:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_keyboard_controls_buttons_reset_pause_and_step(cx: &mut TestAppContext) {
    let (_directory, window_handle, _shell, panel) =
        mount_board_sim_panel(cx, au_v2_io_binding(), running_io_snapshot());

    let send_key = |window: &mut gpui_kit::Window,
                    cx: &mut gpui_kit::App,
                    key: &str,
                    key_char: Option<&str>,
                    down: bool| {
        let keystroke = gpui_kit::Keystroke {
            modifiers: Default::default(),
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        };
        if down {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        } else {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyUpEvent { keystroke }),
                cx,
            );
        }
        window.render_frame(cx);
    };

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("board-sim-footer").is_some());
        window.focus(&panel.read(cx).focus_handle(cx), cx);
        window.render_frame(cx);

        // Press and release all 5 Io buttons via arrows + Space + Enter, plus R for Reset.
        for (key, key_char) in [
            ("up", None),
            ("space", Some(" ")),
            ("enter", None),
            ("down", None),
            ("left", None),
            ("right", None),
            ("r", Some("r")),
        ] {
            send_key(window, cx, key, key_char, true);
            send_key(window, cx, key, key_char, false);
        }

        // `P` pauses, `.` steps +1 while paused, `P` resumes.
        send_key(window, cx, "p", Some("p"), true);
        send_key(window, cx, "p", Some("p"), false);
        assert!(!panel.read(cx).is_running());

        send_key(window, cx, ".", Some("."), true);
        send_key(window, cx, ".", Some("."), false);
        assert_eq!(panel.read(cx).total_cycles(), 501);

        send_key(window, cx, "p", Some("p"), true);
        send_key(window, cx, "p", Some("p"), false);
        assert!(panel.read(cx).is_running());

        assert_eq!(
            *panel.read(cx).sent_commands.borrow(),
            vec![
                SimCommand::Button(0, true),
                SimCommand::Button(0, false),
                SimCommand::Button(1, true),
                SimCommand::Button(1, false),
                SimCommand::Button(1, true),
                SimCommand::Button(1, false),
                SimCommand::Button(2, true),
                SimCommand::Button(2, false),
                SimCommand::Button(3, true),
                SimCommand::Button(3, false),
                SimCommand::Button(4, true),
                SimCommand::Button(4, false),
                SimCommand::Reset(true),
                SimCommand::Reset(false),
                SimCommand::Pause,
                SimCommand::Step(1),
                SimCommand::Resume,
            ]
        );

        // Focusing the rate or capture-duration inputs suppresses board keyboard shortcuts.
        let count_before = panel.read(cx).sent_commands.borrow().len();
        fast_click(window, "board-sim-rate-input", cx);
        send_key(window, cx, "r", Some("r"), true);
        send_key(window, cx, "p", Some("p"), true);
        assert_eq!(
            panel.read(cx).sent_commands.borrow().len(),
            count_before,
            "keyboard bindings must not fire while the rate input is focused"
        );

        fast_click(window, "board-sim-pause", cx);
        let count_paused = panel.read(cx).sent_commands.borrow().len();
        fast_click(window, "board-sim-capture-seconds-input", cx);
        send_key(window, cx, ".", Some("."), true);
        send_key(window, cx, "r", Some("r"), true);
        send_key(window, cx, "p", Some("p"), true);
        assert_eq!(
            panel.read(cx).sent_commands.borrow().len(),
            count_paused,
            "keyboard bindings (including '.') must not fire while capture seconds input is focused"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_virtual_uart_displays_rx_clears_and_sends_tx(cx: &mut TestAppContext) {
    let mut binding = au_v2_io_binding();
    binding.uart = Some(UartBinding {
        rx: Some(BitRef {
            port: "usb_rx".to_owned(),
            bit: 0,
        }),
        tx: Some(BitRef {
            port: "usb_tx".to_owned(),
            bit: 0,
        }),
    });
    let mut snapshot = running_io_snapshot();
    snapshot.uart_rx_bytes = b"Boot OK\n".to_vec();

    let (_directory, window_handle, _shell, panel) = mount_board_sim_panel(cx, binding, snapshot);

    let send_key = |window: &mut gpui_kit::Window,
                    cx: &mut gpui_kit::App,
                    key: &str,
                    key_char: Option<&str>| {
        let keystroke = gpui_kit::Keystroke {
            modifiers: Default::default(),
            key: key.to_owned(),
            key_char: key_char.map(str::to_owned),
        };
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyDownEvent {
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::KeyUpEvent { keystroke }),
            cx,
        );
        window.render_frame(cx);
    };

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("board-sim-uart-toggle").is_some());
        assert!(window.try_find("board-sim-uart-drawer").is_none());

        // Open Virtual UART pane: appears in a vertical split on the right of the board.
        fast_click(window, "board-sim-uart-toggle", cx);
        let stage_bounds = window.find("board-sim-stage").bounds();
        let uart_bounds = window.find("board-sim-uart-drawer").bounds();
        assert!(
            uart_bounds.left() >= stage_bounds.right() - gpui_kit::px(2.0),
            "expected Virtual UART pane on the right of board stage (stage={stage_bounds:?}, uart={uart_bounds:?})"
        );
        assert!(window.try_find("board-sim-uart-log").is_some());
        assert!(window.try_find("board-sim-uart-status").is_none());
        assert!(window.try_find_by_label("RX: usb_rx · TX: usb_tx").is_none());
        assert!(
            window
                .try_find_by_label("Type in terminal to send · Ctrl/Cmd+V pastes to queue")
                .is_none()
        );
        assert!(window.try_find("board-sim-uart-send-input").is_none());
        assert!(window.try_find("board-sim-uart-send").is_none());
        assert!(window.try_find("board-sim-uart-newline").is_none());
        assert_eq!(panel.read(cx).uart_rx_text(), "Boot OK\n");
        let uart_editor = panel.read(cx).uart_editor().clone();
        assert_eq!(uart_editor.read(cx).value().as_ref(), "Boot OK\n");

        // Clear log clears both backing buffer and displayed terminal editor.
        fast_click(window, "board-sim-uart-clear", cx);
        assert_eq!(panel.read(cx).uart_rx_text(), "");
        assert_eq!(uart_editor.read(cx).value().as_ref(), "");

        // Carriage return overwrites cleanly via TerminalBuffer.
        let mut updated = running_io_snapshot();
        updated.uart_rx_bytes = b"hi\rYO\n".to_vec();
        panel.update(cx, |panel, cx| {
            panel.apply_test_snapshot(updated, window, cx);
        });
        window.render_frame(cx);
        assert_eq!(uart_editor.read(cx).value().as_ref(), "YO\n");

        // Configure divider to 50 cyc/bit.
        fast_click(window, "board-sim-uart-cpb-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "50", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Type directly into the Virtual UART terminal without any Send button.
        // Keys overlapping board shortcuts (r, p, ., up, space, enter) must send UART bytes instead.
        let uart_editor = panel.read(cx).uart_editor().clone();
        window.focus(&uart_editor.focus_handle(cx), cx);
        window.render_frame(cx);

        for (key, key_char) in [
            ("j", Some("J")),
            ("r", Some("r")),
            ("p", Some("p")),
            (".", Some(".")),
            ("up", None),
            ("down", None),
            ("left", None),
            ("right", None),
            ("backspace", None),
            ("tab", None),
            ("escape", None),
            ("space", Some(" ")),
            ("enter", None),
        ] {
            send_key(window, cx, key, key_char);
        }

        // Paste text via Ctrl/Cmd+V queues normalized bytes directly to UART.
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("Justin\r\n".to_owned()));
        fast_press(window, &mod_key("v"), cx);

        let commands = panel.read(cx).sent_commands.borrow().clone();
        assert_eq!(
            commands,
            vec![
                SimCommand::SetUartCyclesPerBit(50),
                SimCommand::SendUart(b"J".to_vec()),
                SimCommand::SendUart(b"r".to_vec()),
                SimCommand::SendUart(b"p".to_vec()),
                SimCommand::SendUart(b".".to_vec()),
                SimCommand::SendUart(b"\x1b[A".to_vec()),
                SimCommand::SendUart(b"\x1b[B".to_vec()),
                SimCommand::SendUart(b"\x1b[D".to_vec()),
                SimCommand::SendUart(b"\x1b[C".to_vec()),
                SimCommand::SendUart(vec![0x08]),
                SimCommand::SendUart(vec![b'\t']),
                SimCommand::SendUart(vec![0x1b]),
                SimCommand::SendUart(b" ".to_vec()),
                SimCommand::SendUart(b"\n".to_vec()),
                SimCommand::SendUart(b"Justin\n".to_vec()),
            ]
        );
        assert!(panel.read(cx).is_running());

        // Copy shortcut still reaches the read-only editor without transmitting 'c'.
        uart_editor.update(cx, |state, cx| {
            state.set_selected_range(0..2, cx);
        });
        window.render_frame(cx);
        fast_press(window, &mod_key("c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("YO".to_owned())
        );
        assert_eq!(panel.read(cx).sent_commands.borrow().len(), commands.len());
    })
    .unwrap();
}

#[gpui_kit::test]
fn interactive_simulator_capture_wave_dispatches_command_and_opens_simulation_panel(
    cx: &mut TestAppContext,
) {
    let (_directory, window_handle, shell, panel) =
        mount_board_sim_panel(cx, au_v2_io_binding(), running_io_snapshot());
    let wave_dir = TestDirectory::new();
    let sample_vcd = write_sample_vcd(&wave_dir, "board_capture.vcd");

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("board-sim-capture-wave").is_some());
        assert!(window.try_find("board-sim-capture-seconds-input").is_some());
        assert!(window.try_find("board-sim-capture-presets").is_some());
        assert!(window.try_find("board-sim-capture-cycles").is_none());
        assert_eq!(
            panel
                .read(cx)
                .capture_seconds_input()
                .read(cx)
                .value()
                .as_ref(),
            "1"
        );

        // Default 1 s starts live duration capture, switches button to Stop Capture, and does not open SimulationPanel yet.
        fast_click(window, "board-sim-capture-wave", cx);

        let commands = panel.read(cx).sent_commands.borrow().clone();
        assert_eq!(commands.len(), 1);
        assert!(matches!(
            &commands[0],
            SimCommand::CaptureWaveform {
                limit: CaptureLimit::Duration(d),
                ..
            } if *d == Duration::from_secs(1)
        ));
        assert!(window.try_find_by_label("Stop Capture").is_some());
        assert_eq!(
            window.find("board-sim-capture-presets").disabled(),
            Some(true)
        );
        assert!(window.try_find("board-sim-capture-status").is_some());
        assert_eq!(shell.read(cx).simulation_panels.len(), 0);

        // Live progress snapshot updates footer status without opening SimulationPanel prematurely.
        let mut in_progress = running_io_snapshot();
        in_progress.total_cycles = 5_500;
        in_progress.active_capture = Some(CaptureProgress {
            id: 1,
            captured_cycles: 5_000,
            elapsed: Duration::from_millis(500),
            target_duration: Some(Duration::from_secs(1)),
            target_cycles: None,
        });
        panel.update(cx, |panel, cx| {
            panel.apply_test_snapshot(in_progress, window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("board-sim-capture-status").is_some());
        assert_eq!(
            panel.read(cx).capture_status_text(),
            Some("Capturing 0.5 / 1 s (5000 cycles)…")
        );
        assert_eq!(shell.read(cx).simulation_panels.len(), 0);

        // Clicking Stop Capture while active dispatches StopCapture.
        fast_click(window, "board-sim-capture-wave", cx);
        assert_eq!(
            panel.read(cx).sent_commands.borrow().last(),
            Some(&SimCommand::StopCapture)
        );

        // A failed/empty capture resets controls back to Capture Wave without switching tabs.
        let mut failed_capture = running_io_snapshot();
        failed_capture.total_cycles = 5_500;
        failed_capture.last_capture = Some(WaveformCapture {
            id: 1,
            cycles: 0,
            output_path: sample_vcd.clone(),
            error: Some("capture stopped before any clock cycles ran".to_owned()),
        });
        panel.update(cx, |panel, cx| {
            panel.apply_test_snapshot(failed_capture, window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find_by_label("Capture Wave").is_some());
        assert_ne!(
            window.find("board-sim-capture-presets").disabled(),
            Some(true)
        );
        assert_eq!(shell.read(cx).simulation_panels.len(), 0);

        // Enter a custom fractional duration (0.25 s) -> dispatches 250 ms live capture.
        fast_click(window, "board-sim-capture-seconds-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "0.25", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "board-sim-capture-wave", cx);

        let commands = panel.read(cx).sent_commands.borrow().clone();
        assert_eq!(commands.len(), 3);
        assert!(matches!(
            &commands[2],
            SimCommand::CaptureWaveform {
                limit: CaptureLimit::Duration(d),
                ..
            } if *d == Duration::from_millis(250)
        ));

        // Reset capture #2 via Restart so controls re-enable on the same tab.
        fast_click(window, "board-sim-restart", cx);
        assert!(window.try_find_by_label("Capture Wave").is_some());

        // Invalid duration ("0") disables Capture Wave.
        fast_click(window, "board-sim-capture-seconds-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "0", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("board-sim-capture-wave").disabled(), Some(true));

        // Quick-select preset ("2 s") updates the input and re-enables Capture Wave.
        fast_click(window, "board-sim-capture-presets", cx);
        let preset_item = window.find_by_label("2 s");
        fast_click(window, preset_item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            panel
                .read(cx)
                .capture_seconds_input()
                .read(cx)
                .value()
                .as_ref(),
            "2"
        );
        assert_ne!(window.find("board-sim-capture-wave").disabled(), Some(true));

        // Clicking Capture Wave while paused starts capture and automatically resumes simulation.
        fast_click(window, "board-sim-pause", cx);
        assert!(!panel.read(cx).is_running());

        fast_click(window, "board-sim-capture-wave", cx);
        assert!(panel.read(cx).is_running());

        let commands = panel.read(cx).sent_commands.borrow().clone();
        assert_eq!(commands.len(), 7);
        assert_eq!(commands[3], SimCommand::Restart);
        assert_eq!(commands[4], SimCommand::Pause);
        assert!(matches!(
            &commands[5],
            SimCommand::CaptureWaveform {
                limit: CaptureLimit::Duration(d),
                ..
            } if *d == Duration::from_secs(2)
        ));
        assert_eq!(commands[6], SimCommand::Resume);

        // Delivering a completed capture snapshot opens SimulationPanel with the captured waveform.
        let mut completed = running_io_snapshot();
        completed.total_cycles = 20_500;
        completed.last_capture = Some(WaveformCapture {
            id: 1,
            cycles: 20_000,
            output_path: sample_vcd.clone(),
            error: None,
        });
        panel.update(cx, |panel, cx| {
            panel.apply_test_snapshot(completed, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            shell.read(cx).simulation_panels.len(),
            1,
            "expected Capture Wave completion to open SimulationPanel"
        );
        assert!(window.try_find("simulation-panel").is_some());
        let sim = shell.read(cx).shared.simulation.borrow();
        assert_eq!(sim.tests.len(), 1);
        assert_eq!(sim.selected_test, Some(0));
        assert!(
            sim.selected_waveform().is_some(),
            "expected captured VCD waveform to load into SimulationPanel"
        );
    })
    .unwrap();
}

const FSM_DEMO_LUCID: &str = r#"module fsm_demo (
    input clk,
    input rst,
    output out_byte[8]
) {
    enum States { IDLE, START_BIT, TX_BYTE, DONE }

    .clk(clk) {
        .rst(rst) {
            dff state[$width(States)](#INIT(States.IDLE))
        }
    }

    always {
        out_byte = 8h00
        case (state.q) {
            States.IDLE: state.d = States.START_BIT
            States.START_BIT: state.d = States.TX_BYTE
            States.TX_BYTE: state.d = States.DONE
            default: state.d = States.IDLE
        }
    }
}
"#;

fn write_fsm_vcd(dir: &TestDirectory, name: &str) -> PathBuf {
    let path = dir.0.join(name);
    fs::write(
        &path,
        r#"$timescale 1ns $end
$scope module TOP $end
$scope module fsm_demo $end
$var wire 1 ! clk $end
$var wire 1 " rst $end
$var wire 8 # out_byte $end
$var wire 2 $ D_state_q $end
$var wire 2 % D_state_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
1"
b00000000 #
b00 $
b01 %
#5
1!
#10
0!
0"
b00011010 #
b01 $
b10 %
#15
1!
#20
0!
b01000010 #
b10 $
b11 %
#25
1!
#30
0!
b00011010 #
b11 $
b00 %
#35
1!
#40
0!
b00000000 #
b00 $
b01 %
"#,
    )
    .unwrap();
    path
}

fn fsm_demo_ports() -> Vec<PortShape> {
    vec![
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
            lucid_name: "out_byte".to_owned(),
            sv_name: "out_byte".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 8,
            layout: Layout::Bits,
        },
    ]
}

fn stream_fsm_simulation_run(
    cx: &mut TestAppContext,
) -> (
    TestDirectory,
    TestDirectory,
    PathBuf,
    PathBuf,
    PathBuf,
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
) {
    let (directory, project_path) = project();
    let fsm_source = create_project_file(
        &project_path,
        "source/fsm_demo.luc",
        NewFileKind::Lucid,
        FSM_DEMO_LUCID,
    )
    .unwrap();
    let wave_dir = TestDirectory::new();
    let vcd = write_fsm_vcd(&wave_dir, "fsm_demo.vcd");
    let state_offset = FSM_DEMO_LUCID.find("state[").unwrap() as u32;
    let name_map_path = wave_dir.0.join("name_map.json");
    let name_map = serde_json::json!({
        "modules": [{
            "lucid_module": "fsm_demo",
            "lucid_file": fsm_source.display().to_string(),
            "sv_module": "fsm_demo",
            "sv_file": "fsm_demo.sv",
            "signals": [
                {
                    "lucid_name": "state.q",
                    "sv_name": "D_state_q",
                    "kind": "DffQ",
                    "start": state_offset,
                    "end": state_offset + 5
                },
                {
                    "lucid_name": "state.d",
                    "sv_name": "D_state_d",
                    "kind": "DffD",
                    "start": state_offset,
                    "end": state_offset + 5
                }
            ]
        }]
    });
    fs::write(&name_map_path, serde_json::to_string(&name_map).unwrap()).unwrap();

    let py_file = project_path.parent().unwrap().join("testbench/test_fsm.py");

    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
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
    })
    .unwrap();

    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: py_file.clone(),
            name: "fsm_transitions".to_owned(),
            kind: TestKind::Python,
            status: TestStatus::Passed,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 40_000,
            wall_ms: 8,
            waveform: Some(vcd.clone()),
            output: "     0.00ns INFO     fsm_transitions passed\n".to_owned(),
            target_module: Some("fsm_demo".to_owned()),
            ports: fsm_demo_ports(),
            name_map: Some(name_map_path),
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "1 passed".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    (
        directory,
        wave_dir,
        project_path,
        fsm_source,
        vcd,
        window_handle,
        shell,
    )
}

#[gpui_kit::test]
fn waveform_decodes_lucid_fsm_state_names_and_supports_raw_radix_override(cx: &mut TestAppContext) {
    let (_directory, _wave_dir, _project_path, _fsm_source, _vcd, window_handle, shell) =
        stream_fsm_simulation_run(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "sim-scope-internal", cx);

        let sim = shell.read(cx).shared.simulation.borrow();
        let wave = sim.selected_waveform().expect("loaded waveform").clone();
        let state_sig = crate::panels::simulation::find_signal_by_id(&wave, "internal/state.q")
            .expect("expected internal/state.q signal")
            .clone();
        assert_eq!(
            sim.viewport.effective_radix(&state_sig),
            alchitry_waveform::ValueRadix::Enum
        );
        let at = |ps: u64| {
            let val = state_sig.value_at(ps).unwrap();
            sim.viewport.format_signal_value(
                &state_sig,
                &val,
                sim.viewport.effective_radix(&state_sig),
            )
        };
        assert_eq!(at(0), "IDLE");
        assert_eq!(at(10_000), "START_BIT");
        assert_eq!(at(20_000), "TX_BYTE");
        assert_eq!(at(30_000), "DONE");
        assert_eq!(at(40_000), "IDLE");
        drop(sim);

        // Move cursor to 20 ns and confirm decoded state name renders in the signal list value cell.
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .jump_to_time(20_000);
        window.render_frame(cx);

        // Overriding radix to Hex displays raw hex (`0x2`), while Auto returns `TX_BYTE`.
        {
            let mut sim = shell.read(cx).shared.simulation.borrow_mut();
            sim.viewport.radix_overrides.insert(
                "internal/state.q".to_owned(),
                alchitry_waveform::ValueRadix::Hex,
            );
            let radix = sim.viewport.effective_radix(&state_sig);
            assert_eq!(radix, alchitry_waveform::ValueRadix::Hex);
            let val = state_sig.value_at(20_000).unwrap();
            assert_eq!(
                sim.viewport.format_signal_value(&state_sig, &val, radix),
                "0x2"
            );

            sim.viewport.radix_overrides.remove("internal/state.q");
            let auto_radix = sim.viewport.effective_radix(&state_sig);
            assert_eq!(auto_radix, alchitry_waveform::ValueRadix::Enum);
            assert_eq!(
                sim.viewport
                    .format_signal_value(&state_sig, &val, auto_radix),
                "TX_BYTE"
            );
        }
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_pinning_reordering_and_layout_persistence_survive_reload(cx: &mut TestAppContext) {
    let (_directory, _wave_dir, project_path, _fsm_source, vcd, window_handle, shell) =
        stream_fsm_simulation_run(cx);
    let project_root = project_path.parent().unwrap().to_path_buf();
    let py_file = project_root.join("testbench/test_fsm.py");

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).simulation_panels[0].clone();

        // Pin an internal signal and a port signal, reorder them, and set radix/filter prefs.
        panel.update(cx, |panel, cx| {
            panel.toggle_pin_signal("internal/state.q", cx);
            panel.toggle_pin_signal("ports/out_byte", cx);
            panel.move_pinned_signal_up(1, cx);
        });
        {
            let mut sim = shell.read(cx).shared.simulation.borrow_mut();
            sim.viewport.radix_overrides.insert(
                "ports/out_byte".to_owned(),
                alchitry_waveform::ValueRadix::Binary,
            );
            sim.viewport.hide_static = true;
            sim.persist_selected_layout(Some(&project_root));
        }
        window.render_frame(cx);

        // Even under Ports scope, Pinned group appears at top with both pinned signals in reordered order.
        let sim = shell.read(cx).shared.simulation.borrow();
        let wave = sim.selected_waveform().unwrap();
        let rows = crate::panels::simulation::flatten_visible_rows(wave, &sim.viewport);
        assert!(matches!(
            &rows[0],
            crate::panels::simulation::VisibleRow::GroupHeader { id, label, signal_count: 2, .. }
            if id == "pinned" && label == "Pinned"
        ));
        assert!(matches!(
            &rows[1],
            crate::panels::simulation::VisibleRow::Signal { signal, pinned_index: Some(0), .. }
            if signal.id == "ports/out_byte"
        ));
        assert!(matches!(
            &rows[2],
            crate::panels::simulation::VisibleRow::Signal { signal, pinned_index: Some(1), .. }
            if signal.id == "internal/state.q"
        ));
        drop(sim);

        // Verify .alchitry/waveform_layouts.json was persisted on disk.
        let layouts_file = crate::panels::simulation::state::waveform_layouts_path(&project_root);
        assert!(
            layouts_file.is_file(),
            "expected layout file at {}",
            layouts_file.display()
        );

        // Simulate a completely fresh SimulationModel (as if reopening project & re-running testbench).
        *shell.read(cx).shared.simulation.borrow_mut() =
            crate::panels::simulation::SimulationModel::default();
        {
            let mut sim = shell.read(cx).shared.simulation.borrow_mut();
            sim.begin_run(SimulationJobConfig::all());
            sim.push_report(TestReport {
                file: py_file,
                name: "fsm_transitions".to_owned(),
                kind: TestKind::Python,
                status: TestStatus::Passed,
                message: None,
                traceback: None,
                location: None,
                sim_time_ps: 40_000,
                wall_ms: 8,
                waveform: Some(vcd),
                output: String::new(),
                target_module: Some("fsm_demo".to_owned()),
                ports: fsm_demo_ports(),
                name_map: None,
            });
        }
        panel.update(cx, |panel, cx| panel.on_simulation_updated(cx));
        window.render_frame(cx);

        // Verify pinned order, radix override, and hide_static were restored from disk!
        let sim = shell.read(cx).shared.simulation.borrow();
        assert_eq!(
            sim.viewport.pinned_signals,
            vec!["ports/out_byte".to_owned(), "internal/state.q".to_owned()]
        );
        assert_eq!(
            sim.viewport.radix_overrides.get("ports/out_byte"),
            Some(&alchitry_waveform::ValueRadix::Binary)
        );
        assert!(sim.viewport.hide_static);
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_value_search_jumps_cursor_for_hex_bin_dec_and_fsm_state_names(cx: &mut TestAppContext) {
    let (_directory, _wave_dir, _project_path, _fsm_source, _vcd, window_handle, shell) =
        stream_fsm_simulation_run(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("sim-value-search-bar").is_some());
        assert!(window.try_find("sim-value-search-prev").is_some());
        assert!(window.try_find("sim-value-search-next").is_some());

        let panel = shell.read(cx).simulation_panels[0].clone();
        let search_input = panel.read(cx).value_search_input.clone();

        // Select collapsed lazy FSM state signal and search by state name "TX_BYTE" -> 20 ns.
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .selected_signal_id = Some("internal/state.q".to_owned());
        search_input.update(cx, |input, cx| {
            input.set_value("TX_BYTE", window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
    })
    .unwrap();
    // Wait for background wellen decode to complete the queued jump without blocking the UI thread.
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).simulation_panels[0].clone();
        let search_input = panel.read(cx).value_search_input.clone();
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(20_000)
        );

        // Search "IDLE" (occurs at 0 and 40_000): Next -> 40_000, Prev -> 0.
        search_input.update(cx, |input, cx| {
            input.set_value("IDLE", window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(40_000)
        );
        fast_click(window, "sim-value-search-prev", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(0)
        );

        // Select out_byte bus and search hex "0x1A" (occurs at 10_000 and 30_000).
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .selected_signal_id = Some("ports/out_byte".to_owned());
        search_input.update(cx, |input, cx| {
            input.set_value("0x1A", window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(10_000)
        );
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(30_000)
        );
        fast_click(window, "sim-value-search-prev", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(10_000)
        );

        // Binary search "0b01000010" (0x42 at 20_000).
        search_input.update(cx, |input, cx| {
            input.set_value("0b01000010", window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(20_000)
        );

        // Unmatched value shows status indicator and leaves cursor unchanged.
        search_input.update(cx, |input, cx| {
            input.set_value("NONEXISTENT", window, cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("sim-value-search-status").is_some());
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(20_000)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_jump_to_source_opens_lucid_declaration_in_editor(cx: &mut TestAppContext) {
    let (_directory, _wave_dir, _project_path, fsm_source, _vcd, window_handle, shell) =
        stream_fsm_simulation_run(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).simulation_panels[0].clone();
        let wave = shell
            .read(cx)
            .shared
            .simulation
            .borrow()
            .selected_waveform()
            .unwrap()
            .clone();
        let state_sig = crate::panels::simulation::find_signal_by_id(&wave, "internal/state.q")
            .unwrap()
            .clone();
        let jumped = panel.update(cx, |panel, cx| {
            panel.jump_to_signal_source(&state_sig, window, cx)
        });
        assert!(
            jumped,
            "expected Jump to Source to resolve internal/state.q"
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let expected_offset = FSM_DEMO_LUCID.find("state[").unwrap();
        let opened_panel = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| {
                let file_id = entry.panel.read(cx).file;
                shell
                    .read(cx)
                    .shared
                    .documents
                    .borrow()
                    .get(file_id)
                    .is_some_and(|doc| doc.path == fsm_source)
            })
            .expect("expected fsm_demo.luc to be opened in an editor tab");
        let cursor = opened_panel.panel.read(cx).editor.read(cx).selected_range();
        assert_eq!(cursor, expected_offset..expected_offset);

        // Also test Jump to Source for port `out_byte`.
        let panel = shell.read(cx).simulation_panels[0].clone();
        let wave = shell
            .read(cx)
            .shared
            .simulation
            .borrow()
            .selected_waveform()
            .unwrap()
            .clone();
        let port_sig = crate::panels::simulation::find_signal_by_id(&wave, "ports/out_byte")
            .unwrap()
            .clone();
        assert!(panel.update(cx, |panel, cx| {
            panel.jump_to_signal_source(&port_sig, window, cx)
        }));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let expected_port_offset = FSM_DEMO_LUCID.find("out_byte[8]").unwrap();
        let opened_panel = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| {
                let file_id = entry.panel.read(cx).file;
                shell
                    .read(cx)
                    .shared
                    .documents
                    .borrow()
                    .get(file_id)
                    .is_some_and(|doc| doc.path == fsm_source)
            })
            .expect("expected fsm_demo.luc editor tab");
        let cursor = opened_panel.panel.read(cx).editor.read(cx).selected_range();
        assert_eq!(cursor, expected_port_offset..expected_port_offset);
    })
    .unwrap();
}

#[gpui_kit::test]
fn simulation_panel_expands_multibit_signal_into_individual_bits(cx: &mut TestAppContext) {
    let (_project_dir, _wave_dir, window_handle, shell) = stream_two_test_simulation_run(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        // Select the Python test (3 Ports: clk 1b, rst 1b, value 4b).
        fast_click(window, ("sim-test-row", 0usize), cx);

        // Ports group header is row 0; clk (1b) = row 1, rst (1b) = row 2, value (4b) = row 3.
        assert!(window.try_find(("sim-signal-expand", 1usize)).is_none());
        assert!(window.try_find(("sim-signal-expand", 2usize)).is_none());
        assert!(window.try_find(("sim-signal-expand", 3usize)).is_some());
        assert!(window.try_find(("sim-signal-row", 4usize)).is_none());

        // Clicking expand on `value` reveals its 4 individual bit rows (rows 4..=7).
        fast_click(window, ("sim-signal-expand", 3usize), cx);
        assert!(
            shell
                .read(cx)
                .shared
                .simulation
                .borrow()
                .viewport
                .expanded_signals
                .contains("ports/value")
        );
        assert!(window.try_find(("sim-signal-row", 4usize)).is_some());
        assert!(window.try_find(("sim-signal-row", 7usize)).is_some());
        assert!(window.try_find(("sim-signal-row", 8usize)).is_none());

        // Clicking expand again collapses the bit rows.
        fast_click(window, ("sim-signal-expand", 3usize), cx);
        assert!(window.try_find(("sim-signal-row", 4usize)).is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_value_search_isolates_sibling_struct_slices_and_async_lazy_loads(
    cx: &mut TestAppContext,
) {
    use alchitry_waveform::{Layout, PortShape};

    let (_directory, project_path) = project();
    let wave_dir = TestDirectory::new();
    let vcd = wave_dir.0.join("struct_and_lazy.vcd");
    // 8-bit struct `pair` = { a[3:0] (lsb 0), b[3:0] (lsb 4) } + collapsed internal `hidden_sig`.
    // At t=0:  pair = 0x15 (a=0x5, b=0x1), hidden_sig = 0xAA
    // At t=10: pair = 0x25 (a=0x5, b=0x2), hidden_sig = 0x55
    // At t=20: pair = 0x27 (a=0x7, b=0x2)
    // At t=30: pair = 0x57 (a=0x7, b=0x5)
    // -> `pair.a` equals 0x5 at t=0 only (1 match)
    // -> `pair.b` equals 0x5 at t=30 only (1 match at a different timestamp)
    // -> `pair.a` equals 0x7 at t=20 only; `pair.b` NEVER equals 0x7 (0 matches)
    std::fs::write(
        &vcd,
        concat!(
            "$timescale 1ns $end\n",
            "$scope module TOP $end\n",
            "$scope module dut $end\n",
            "$var wire 1 ! clk $end\n",
            "$var wire 8 \" pair $end\n",
            "$var wire 8 # hidden_sig $end\n",
            "$upscope $end\n",
            "$upscope $end\n",
            "$enddefinitions $end\n",
            "#0\n",
            "0!\n",
            "b00010101 \"\n",
            "b10101010 #\n",
            "#10\n",
            "1!\n",
            "b00100101 \"\n",
            "b01010101 #\n",
            "#20\n",
            "0!\n",
            "b00100111 \"\n",
            "#30\n",
            "1!\n",
            "b01010111 \"\n",
        ),
    )
    .unwrap();

    let ports = vec![
        PortShape {
            lucid_name: "clk".to_owned(),
            sv_name: "clk".to_owned(),
            direction: "input".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "pair".to_owned(),
            sv_name: "pair".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 8,
            layout: Layout::Struct {
                members: vec![
                    ("a".to_owned(), 0, 4, false, Layout::Bits),
                    ("b".to_owned(), 4, 4, false, Layout::Bits),
                ],
            },
        },
    ];

    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    let py_file = project_path.parent().unwrap().join("tests/test_struct.py");

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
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
    })
    .unwrap();

    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: py_file,
            name: "struct_and_lazy".to_owned(),
            kind: TestKind::Python,
            status: TestStatus::Passed,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 30_000,
            wall_ms: 5,
            waveform: Some(vcd),
            output: "passed\n".to_owned(),
            target_module: Some("dut".to_owned()),
            ports,
            name_map: None,
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "1 passed".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // 1. B2: Switching between sibling struct slices (`pair.a` vs `pair.b`) must NOT reuse cached
    // value-search matches from the sibling slice even though they share the same parent transitions.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).simulation_panels[0].clone();
        let search_input = panel.read(cx).value_search_input.clone();

        // Select `pair.a`, search `0x7` -> matches at 20_000 ps.
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .selected_signal_id = Some("ports/pair.a".to_owned());
        search_input.update(cx, |input, cx| {
            input.set_value("0x7", window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(20_000)
        );
        assert_eq!(window.find("sim-value-search-status").label(), Some("1/1"));

        // Switch selection to sibling `pair.b` with the same query `0x7`:
        // `pair.b` never reaches 0x7, so status MUST update to "Not found" (not stale "1/1" from `pair.a`).
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .selected_signal_id = Some("ports/pair.b".to_owned());
        window.render_frame(cx);
        assert_eq!(
            window.find("sim-value-search-status").label(),
            Some("Not found")
        );

        // Also verify `0x5`, which occurs on `pair.a` at 0 ps and on `pair.b` at 30_000 ps.
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .selected_signal_id = Some("ports/pair.a".to_owned());
        search_input.update(cx, |input, cx| {
            input.set_value("0x5", window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(0)
        );
        shell
            .read(cx)
            .shared
            .simulation
            .borrow_mut()
            .viewport
            .selected_signal_id = Some("ports/pair.b".to_owned());
        window.render_frame(cx);
        fast_click(window, "sim-value-search-next", cx);
        assert_eq!(
            shell.read(cx).shared.simulation.borrow().viewport.cursor_ps,
            Some(30_000)
        );

        // 2. Async background lazy loading: `internal/hidden_sig` starts unloaded, expanding the
        // Internal scope schedules a background decode without blocking render_frame.
        {
            let sim = shell.read(cx).shared.simulation.borrow();
            let wave = sim.selected_waveform().unwrap();
            let hidden =
                crate::panels::simulation::find_signal_by_id(wave, "internal/hidden_sig").unwrap();
            assert!(
                !hidden.is_loaded(),
                "collapsed internal signal must remain unloaded before expansion"
            );
        }

        fast_click(window, "sim-scope-internal", cx);
        window.render_frame(cx);
    })
    .unwrap();

    // Let background executor finish the scheduled preload_many task.
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let sim = shell.read(cx).shared.simulation.borrow();
        let wave = sim.selected_waveform().unwrap();
        let hidden =
            crate::panels::simulation::find_signal_by_id(wave, "internal/hidden_sig").unwrap();
        assert!(
            hidden.is_loaded(),
            "expanding Internal scope must decode visible lazy signals on the background thread"
        );
        assert_eq!(
            hidden.value_at_if_loaded(10_000),
            Some(Some(alchitry_waveform::SignalValueKind::from_u64(0x55, 8)))
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_lazy_value_search_and_edge_jumps_are_non_blocking_and_respect_cancellation(
    cx: &mut TestAppContext,
) {
    use alchitry_waveform::{Layout, PortShape};

    let (_directory, project_path) = project();
    let wave_dir = TestDirectory::new();
    let vcd = wave_dir.0.join("lazy_jumps.vcd");
    std::fs::write(
        &vcd,
        concat!(
            "$timescale 1ns $end\n",
            "$scope module TOP $end\n",
            "$scope module dut $end\n",
            "$var wire 1 ! clk $end\n",
            "$var wire 8 \" lazy_val $end\n",
            "$var wire 8 # lazy_edge $end\n",
            "$var wire 8 $ lazy_cancel $end\n",
            "$upscope $end\n",
            "$upscope $end\n",
            "$enddefinitions $end\n",
            "#0\n",
            "0!\n",
            "b00000001 \"\n",
            "b00010000 #\n",
            "b00000000 $\n",
            "#10\n",
            "1!\n",
            "b00100000 #\n",
            "#20\n",
            "0!\n",
            "b01010101 \"\n",
            "#30\n",
            "1!\n",
            "b10101010 $\n",
        ),
    )
    .unwrap();

    let ports = vec![PortShape {
        lucid_name: "clk".to_owned(),
        sv_name: "clk".to_owned(),
        direction: "input".to_owned(),
        signed: false,
        bits: 1,
        layout: Layout::Bits,
    }];

    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    let py_file = project_path
        .parent()
        .unwrap()
        .join("tests/test_lazy_jumps.py");

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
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
    })
    .unwrap();

    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: py_file,
            name: "lazy_jumps".to_owned(),
            kind: TestKind::Python,
            status: TestStatus::Passed,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 30_000,
            wall_ms: 5,
            waveform: Some(vcd),
            output: "passed\n".to_owned(),
            target_module: Some("dut".to_owned()),
            ports,
            name_map: None,
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "1 passed".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // 1. Unclaimed lazy signal: jump_value_match returns false without synchronous decode,
    //    schedules background preload, and lands on 0x55 @ 20_000 ps once background work finishes.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let panel = shell.read(cx).simulation_panels[0].clone();
        let search_input = panel.read(cx).value_search_input.clone();

        {
            let mut sim = shell.read(cx).shared.simulation.borrow_mut();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_val").unwrap();
            assert!(!sig.is_loaded());
            sim.viewport.selected_signal_id = Some("internal/lazy_val".to_owned());
        }
        search_input.update(cx, |input, cx| {
            input.set_value("0x55", window, cx);
        });
        // Call jump_value_match directly (no render_frame in between) to exercise unclaimed claim path.
        let jumped_sync = panel.update(cx, |panel, cx| panel.jump_value_match(true, cx));
        assert!(
            !jumped_sync,
            "lazy value search jump must not synchronously block on unloaded signal"
        );
        {
            let sim = shell.read(cx).shared.simulation.borrow();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_val").unwrap();
            assert!(!sig.is_loaded());
            assert!(sig.transitions.is_loading());
            assert_eq!(sim.viewport.cursor_ps, Some(0));
        }
    })
    .unwrap();
    cx.run_until_parked();

    // Verify background preload completed and automatically applied the queued value-search jump.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        {
            let sim = shell.read(cx).shared.simulation.borrow();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_val").unwrap();
            assert!(sig.is_loaded());
            assert_eq!(sim.viewport.cursor_ps, Some(20_000));
        }

        // 2. Already-in-flight lazy signal: selecting `internal/lazy_edge` + rendering claims
        //    background preload in flight; clicking Next Edge queues a pending jump without
        //    blocking and completes once the in-flight preload finishes.
        {
            let mut sim = shell.read(cx).shared.simulation.borrow_mut();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_edge").unwrap();
            assert!(!sig.is_loaded());
            sim.viewport.selected_signal_id = Some("internal/lazy_edge".to_owned());
            sim.viewport.cursor_ps = Some(0);
        }
        window.render_frame(cx);
        fast_click(window, "sim-next-edge", cx);
        {
            let sim = shell.read(cx).shared.simulation.borrow();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_edge").unwrap();
            assert!(!sig.is_loaded());
            assert!(sig.transitions.is_loading());
            assert_eq!(sim.viewport.cursor_ps, Some(0));
        }
    })
    .unwrap();
    cx.run_until_parked();

    // Verify the in-flight preload finished and executed the queued edge jump (0 -> 10_000 ps).
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        {
            let sim = shell.read(cx).shared.simulation.borrow();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_edge").unwrap();
            assert!(sig.is_loaded());
            assert_eq!(sim.viewport.cursor_ps, Some(10_000));
        }

        // 3. Stale pending jump cancellation: queue a value-search jump for 0xAA on unloaded
        //    `internal/lazy_cancel`, then edit the search input before the preload completes.
        let panel = shell.read(cx).simulation_panels[0].clone();
        let search_input = panel.read(cx).value_search_input.clone();
        {
            let mut sim = shell.read(cx).shared.simulation.borrow_mut();
            let wave = sim.selected_waveform().unwrap();
            let sig =
                crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_cancel").unwrap();
            assert!(!sig.is_loaded());
            sim.viewport.selected_signal_id = Some("internal/lazy_cancel".to_owned());
        }
        search_input.update(cx, |input, cx| {
            input.set_value("0xAA", window, cx);
        });
        assert!(!panel.update(cx, |panel, cx| panel.jump_value_match(true, cx)));
        search_input.update(cx, |input, cx| {
            input.set_value("0xBB", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let sim = shell.read(cx).shared.simulation.borrow();
        let wave = sim.selected_waveform().unwrap();
        let sig =
            crate::panels::simulation::find_signal_by_id(wave, "internal/lazy_cancel").unwrap();
        assert!(sig.is_loaded());
        assert_eq!(
            sim.viewport.cursor_ps,
            Some(10_000),
            "editing value search input must cancel the stale queued lazy jump"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn waveform_canvas_drag_scrolls_both_axes_with_fling_momentum(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;

    let (_project_dir, project_path) = project();
    let wave_dir = TestDirectory::new();
    let vcd_path = wave_dir.0.join("tall_wave.vcd");
    let mut vcd =
        String::from("$timescale 1ns $end\n$scope module TOP $end\n$scope module dut $end\n");
    let mut ports = Vec::new();
    for i in 0..40usize {
        let sym = format!("s{i}");
        vcd.push_str(&format!("$var wire 1 {sym} sig_{i:02} $end\n"));
        ports.push(PortShape {
            lucid_name: format!("sig_{i:02}"),
            sv_name: format!("sig_{i:02}"),
            direction: "output".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        });
    }
    vcd.push_str("$upscope $end\n$upscope $end\n$enddefinitions $end\n#0\n");
    for i in 0..40usize {
        vcd.push_str(&format!("0s{i}\n"));
    }
    vcd.push_str("#100\n");
    for i in 0..40usize {
        vcd.push_str(&format!("1s{i}\n"));
    }
    fs::write(&vcd_path, vcd).unwrap();

    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    let test_file = project_path
        .parent()
        .unwrap()
        .join("testbench/test_tall.py");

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
        window.render_frame(cx);
    })
    .unwrap();

    sender
        .send_blocking(JobEvent::TestReport(TestReport {
            file: test_file,
            name: "tall_wave".to_owned(),
            kind: TestKind::Python,
            status: TestStatus::Passed,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 100_000,
            wall_ms: 5,
            waveform: Some(vcd_path),
            output: "PASS tall_wave\n".to_owned(),
            target_module: Some("dut".to_owned()),
            ports,
            name_map: None,
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "1 passed".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    let (panel, canvas_center) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            {
                let mut sim = shell.read(cx).shared.simulation.borrow_mut();
                sim.viewport.view_start_ps = 35_000.0;
                sim.viewport.view_end_ps = 55_000.0;
            }
            let panel = shell.read(cx).simulation_panels[0].clone();
            panel.update(cx, |_, cx| cx.notify());
            window.render_frame(cx);
            let bounds = window.find("sim-waveform-pane").bounds();
            (panel, bounds.center())
        })
        .unwrap();

    let read_state = |cx: &mut TestAppContext| -> (f64, f32) {
        cx.update_window(window_handle.into(), |_, _, cx| {
            let start_ps = shell
                .read(cx)
                .shared
                .simulation
                .borrow()
                .viewport
                .view_start_ps;
            let scroll_y = panel.read(cx).signal_scroll_y();
            (start_ps, scroll_y)
        })
        .unwrap()
    };

    // 1. Diagonal fling (drag left & up): pans forward in time and scrolls signals downward,
    //    then keeps coasting on both axes with decaying per-frame steps.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(canvas_center, None, cx);
        window.pointer_down(canvas_center, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    for step in 1..=3 {
        cx.executor().advance_clock(Duration::from_millis(16));
        let pos = gpui_kit::point(
            canvas_center.x - gpui_kit::px(step as f32 * 24.0),
            canvas_center.y - gpui_kit::px(step as f32 * 20.0),
        );
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(pos, Some(gpui_kit::MouseButton::Left), cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    let release_pos = gpui_kit::point(
        canvas_center.x - gpui_kit::px(72.0),
        canvas_center.y - gpui_kit::px(60.0),
    );
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_up(release_pos, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();

    let (start_after_drag, scroll_after_drag) = read_state(cx);
    assert!(
        start_after_drag > 35_000.0,
        "expected horizontal drag to pan forward in time, got {start_after_drag}"
    );
    assert!(
        scroll_after_drag > 20.0,
        "expected vertical drag to scroll signal rows down, got {scroll_after_drag}"
    );

    let mut prev_start = start_after_drag;
    let mut prev_scroll = scroll_after_drag;
    let mut first_dx = 0.0_f64;
    let mut last_nonzero_dx = 0.0_f64;
    let mut first_dy = 0.0_f32;
    let mut last_nonzero_dy = 0.0_f32;
    for frame in 0..80 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        let (cur_start, cur_scroll) = read_state(cx);
        let dx = cur_start - prev_start;
        let dy = cur_scroll - prev_scroll;
        assert!(dx >= -1e-6, "momentum panned backwards horizontally ({dx})");
        assert!(dy >= -1e-4, "momentum scrolled backwards vertically ({dy})");
        if frame == 0 {
            first_dx = dx;
            first_dy = dy;
        }
        if dx > 1e-3 {
            last_nonzero_dx = dx;
        }
        if dy > 1e-3 {
            last_nonzero_dy = dy;
        }
        prev_start = cur_start;
        prev_scroll = cur_scroll;
    }

    assert!(
        prev_start > start_after_drag + 500.0,
        "expected horizontal fling momentum after release (drag={start_after_drag}, final={prev_start})"
    );
    assert!(
        prev_scroll > scroll_after_drag + 30.0,
        "expected vertical fling momentum after release (drag={scroll_after_drag}, final={prev_scroll})"
    );
    assert!(
        first_dx > last_nonzero_dx && first_dy > last_nonzero_dy,
        "expected friction decay to shrink per-frame steps (dx: {first_dx} -> {last_nonzero_dx}, dy: {first_dy} -> {last_nonzero_dy})"
    );

    // 2. Catching an active fling with pointer_down cancels momentum immediately.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(canvas_center, None, cx);
        window.pointer_down(canvas_center, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    for step in 1..=2 {
        cx.executor().advance_clock(Duration::from_millis(16));
        let pos = gpui_kit::point(
            canvas_center.x + gpui_kit::px(step as f32 * 25.0),
            canvas_center.y + gpui_kit::px(step as f32 * 20.0),
        );
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(pos, Some(gpui_kit::MouseButton::Left), cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    cx.update_window(window_handle.into(), |_, window, cx| {
        let up_pos = gpui_kit::point(
            canvas_center.x + gpui_kit::px(50.0),
            canvas_center.y + gpui_kit::px(40.0),
        );
        window.pointer_up(up_pos, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_millis(16));
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        // Click down without moving to catch/stop momentum.
        window.pointer_move(canvas_center, None, cx);
        window.pointer_down(canvas_center, gpui_kit::MouseButton::Left, cx);
        window.pointer_up(canvas_center, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    let caught = read_state(cx);
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    let after_catch = read_state(cx);
    assert!(
        (after_catch.0 - caught.0).abs() < 1e-4 && (after_catch.1 - caught.1).abs() < 1e-4,
        "expected pointer click to stop fling momentum (caught={caught:?}, after={after_catch:?})"
    );

    // 3. Reduced motion still allows direct 2D drag without momentum coasting.
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(canvas_center, None, cx);
        window.pointer_down(canvas_center, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_millis(16));
    let rm_end = gpui_kit::point(
        canvas_center.x - gpui_kit::px(40.0),
        canvas_center.y - gpui_kit::px(30.0),
    );
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(rm_end, Some(gpui_kit::MouseButton::Left), cx);
        window.pointer_up(rm_end, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    let rm_at_release = read_state(cx);
    for _ in 0..5 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    let rm_after = read_state(cx);
    assert!(
        (rm_after.0 - rm_at_release.0).abs() < 1e-4 && (rm_after.1 - rm_at_release.1).abs() < 1e-4,
        "expected reduced motion to skip momentum coasting (release={rm_at_release:?}, after={rm_after:?})"
    );
}
