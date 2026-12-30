//! Release-mode headless GPUI frame-time benchmarks targeting a 144 FPS (`6.94 ms`) budget.
//!
//! Run on demand with:
//! ```bash
//! cargo test --release -p alchitry_gui ui_tests::perf_bench -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Each scenario warms up the view, then measures `window.render_frame(cx)` across repeated
//! interactive frames (hover, pan, zoom, scroll, typing, live streaming, or board animation),
//! reporting `p50`, `p95`, `p99`, and `max` CPU frame times against the 144 Hz frame budget.

use std::{sync::Arc, time::Instant};

use alchitry_boards::{Board, ConverterVersion};
use alchitry_interface::debugger::{DecodedCapture, DecodedSample};
use alchitry_project::{DebugManifest, DebugTransportChoice, ResolvedDebugProfile};
use alchitry_sim::{
    BoardBinding, BoardSnapshot, IoBinding, IoSnapshot, TestKind, TestReport, TestStatus,
};
use alchitry_waveform::{
    BitState, LoadedWaveform, SignalRole, SignalValueKind, Transition, ValueRadix, WaveGroup,
    WaveSignal,
};
use gpui_kit::{
    AppContext, InputEvent, MouseMoveEvent, ScrollDelta, ScrollEvent, TestAppContext, Window,
    component::dock::PanelId, point, px, test::TestWindowExt,
};

use crate::{
    panels::{
        board_simulation::BoardSimulationPanel,
        debugger::state::manifest_signals_from_specs,
        simulation::{SignalScopeFilter, WaveformLoadState, state::TestEntry},
    },
    services::settings::ScrollbarStyle,
};

use super::support::{fast_click, open_project_for_ui_test, project, workspace};

const BUDGET_144_MS: f64 = 1000.0 / 144.0;
const TARGET_CPU_MS: f64 = 3.5;

#[derive(Debug, Clone, Copy)]
struct FrameStats {
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    avg_ms: f64,
    frames: usize,
}

fn measure_frames(
    window: &mut Window,
    cx: &mut gpui_kit::App,
    warmup: usize,
    samples: usize,
    mut step: impl FnMut(usize, &mut Window, &mut gpui_kit::App),
) -> FrameStats {
    for i in 0..warmup {
        step(i, window, cx);
        window.render_frame(cx);
    }

    let mut durations_ns = Vec::with_capacity(samples);
    for i in 0..samples {
        step(warmup + i, window, cx);
        let start = Instant::now();
        window.render_frame(cx);
        durations_ns.push(start.elapsed().as_nanos() as f64);
    }
    durations_ns.sort_by(|a, b| a.total_cmp(b));

    let pct = |p: f64| -> f64 {
        let idx = (((durations_ns.len() - 1) as f64) * p).round() as usize;
        durations_ns[idx.min(durations_ns.len() - 1)] / 1_000_000.0
    };
    let avg_ms =
        (durations_ns.iter().sum::<f64>() / durations_ns.len().max(1) as f64) / 1_000_000.0;

    FrameStats {
        p50_ms: pct(0.50),
        p95_ms: pct(0.95),
        p99_ms: pct(0.99),
        max_ms: durations_ns.last().copied().unwrap_or(0.0) / 1_000_000.0,
        avg_ms,
        frames: samples,
    }
}

fn report_stats(name: &str, stats: FrameStats) {
    let status = if stats.p99_ms <= TARGET_CPU_MS {
        "PASS (<3.5ms CPU)"
    } else if stats.p99_ms <= BUDGET_144_MS {
        "WARN (3.5-6.94ms)"
    } else {
        "FAIL (>6.94ms 144fps)"
    };
    println!(
        "[PERF] {name:<44} | p50={:6.2}ms | p95={:6.2}ms | p99={:6.2}ms | max={:6.2}ms | avg={:6.2}ms ({}f) | {status}",
        stats.p50_ms, stats.p95_ms, stats.p99_ms, stats.max_ms, stats.avg_ms, stats.frames
    );
}

fn synthetic_lucid_source(lines: usize) -> String {
    let mut out = String::with_capacity(lines * 48);
    out.push_str("module alchitry_top (\n    input clk,\n    input rst_n,\n    output led[8]\n) {\n    sig rst;\n    .clk(clk) {\n        .rst(rst) {\n");
    for i in 0..lines.saturating_sub(16) {
        out.push_str(&format!(
            "            dff counter_{i:04}[16](#INIT(16h{:04X})); // bench line {i}\n",
            i & 0xFFFF
        ));
    }
    out.push_str("        }\n    }\n    always {\n        rst = ~rst_n;\n        led = counter_0000.q[7:0];\n    }\n}\n");
    out
}

fn synthetic_waveform(signal_count: usize, transitions_per_signal: usize) -> Arc<LoadedWaveform> {
    let step_ps = 10_000u64;
    let duration_ps = (transitions_per_signal as u64) * step_ps;
    let mut signals = Vec::with_capacity(signal_count);

    // Primary clock
    let mut clk_transitions = Vec::with_capacity(transitions_per_signal);
    for t in 0..transitions_per_signal {
        clk_transitions.push(Transition {
            time_ps: (t as u64) * step_ps,
            value: SignalValueKind::Bit(if t % 2 == 0 {
                BitState::Zero
            } else {
                BitState::One
            }),
        });
    }
    signals.push(WaveSignal {
        id: "ports/clk".to_owned(),
        name: "clk".to_owned(),
        full_path: "alchitry_top.clk".to_owned(),
        bits: 1,
        signed: false,
        role: SignalRole::Clock,
        is_clock: true,
        is_static: false,
        default_radix: ValueRadix::Binary,
        transitions: clk_transitions,
        children: Vec::new(),
    });

    for idx in 1..signal_count {
        let is_bus = idx % 2 == 1;
        let bits = if is_bus {
            match idx % 3 {
                0 => 8,
                1 => 16,
                _ => 32,
            }
        } else {
            1
        };
        let mut transitions = Vec::with_capacity(transitions_per_signal);
        for t in 0..transitions_per_signal {
            let value = if is_bus {
                let v = ((t as u32).wrapping_mul(2654435761u32) ^ (idx as u32))
                    & (if bits == 32 {
                        u32::MAX
                    } else {
                        (1u32 << bits) - 1
                    });
                SignalValueKind::Bits(format!("{v:0width$b}", width = bits as usize))
            } else {
                SignalValueKind::Bit(if (t + idx) % 3 == 0 {
                    BitState::One
                } else {
                    BitState::Zero
                })
            };
            transitions.push(Transition {
                time_ps: (t as u64) * step_ps,
                value,
            });
        }
        let role = match idx % 4 {
            0 => SignalRole::Input,
            1 => SignalRole::Output,
            2 => SignalRole::Internal,
            _ => SignalRole::InOut,
        };
        signals.push(WaveSignal {
            id: format!("ports/sig_{idx:03}"),
            name: format!("sig_{idx:03}"),
            full_path: format!("alchitry_top.sig_{idx:03}"),
            bits,
            signed: false,
            role,
            is_clock: false,
            is_static: false,
            default_radix: if is_bus {
                ValueRadix::Hex
            } else {
                ValueRadix::Binary
            },
            transitions,
            children: Vec::new(),
        });
    }

    Arc::new(LoadedWaveform::from_groups(
        duration_ps,
        vec![WaveGroup {
            id: "ports".to_owned(),
            label: "Ports".to_owned(),
            default_expanded: true,
            signals,
            subgroups: Vec::new(),
        }],
    ))
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_workspace_shell_toolbar_animations(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.shared.hardware_debugger_enabled.set(true);
            let mut settings = shell.settings_store.settings().clone();
            settings.show_fps = true;
            let _ = shell.settings_store.update(settings);
            cx.notify();
        });
        window.render_frame(cx);

        let stats = measure_frames(window, cx, 5, 60, |i, _, cx| {
            shell.update(cx, |shell, cx| {
                shell.displayed_fps.fps = if i % 2 == 0 { 144 } else { 143 };
                cx.notify();
            });
        });
        report_stats("workspace_shell_fps_and_anim_notify", stats);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_editor_scroll_and_typing(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let (tab, editor, top_file) = shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.shared.editor_scrollbar.set(ScrollbarStyle::Minimap);
            let top_file = shell
                .shared
                .session
                .borrow()
                .as_ref()
                .unwrap()
                .info
                .top_file
                .unwrap();
            let tab = shell.open_file(top_file, window, cx).unwrap();
            shell
                .shared
                .documents
                .borrow_mut()
                .update_text(top_file, synthetic_lucid_source(2000));
            tab.update(cx, |_, cx| cx.notify());
            let editor = tab.read(cx).editor.clone();
            (tab, editor, top_file)
        });
        window.render_frame(cx);

        // 1. Smooth scroll frames across 2,000-line file with minimap
        let scroll_stats = measure_frames(window, cx, 5, 60, |i, _, cx| {
            editor.update(cx, |state, cx| {
                state.set_scroll_y_f64(-(i as f64) * 28.0, cx);
            });
        });
        report_stats("editor_scroll_2000_lines_minimap", scroll_stats);

        // 2. Typing (document edit + minimap update) in 2,000-line file
        let mut base_source = synthetic_lucid_source(2000);
        let type_stats = measure_frames(window, cx, 3, 25, |i, _, cx| {
            base_source.push_str(if i % 2 == 0 { " " } else { "\n// edit\n" });
            shell.update(cx, |shell, cx| {
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_file, base_source.clone());
                tab.update(cx, |_, cx| cx.notify());
            });
        });
        report_stats("editor_typing_2000_lines_minimap", type_stats);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_output_panel_5000_lines(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let output_panel = shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.shared.build_log_scrollbar.set(ScrollbarStyle::Minimap);
            let lines: Vec<String> = (0..5000)
                .map(|i| match i % 50 {
                    0 => format!("WARNING: [Synth 8-3331] unused port sig_{i} in source/alchitry_top.luc:{}:4", (i % 100) + 1),
                    25 => format!("INFO: [Route 35-16] Router Completed Successfully step {i}"),
                    _ => format!("INFO: [Vivado 12-0000] Processing LUT/FF placement iteration {i}"),
                })
                .collect();
            *shell.shared.job_output.borrow_mut() = lines;
            shell.output_panel.update(cx, |_, cx| cx.notify());
            shell.output_panel.clone()
        });
        let output_id = PanelId::from(output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
        window.render_frame(cx);

        // 1. Unchanged output panel re-renders (e.g., scrolling/hovering)
        let idle_stats = measure_frames(window, cx, 5, 60, |_, _, cx| {
            output_panel.update(cx, |_, cx| cx.notify());
        });
        report_stats("output_panel_5000_lines_rerender", idle_stats);

        // 2. Streaming append (10 new lines arriving each frame during a build)
        let stream_stats = measure_frames(window, cx, 3, 30, |i, _, cx| {
            shell.update(cx, |shell, cx| {
                let mut out = shell.shared.job_output.borrow_mut();
                for j in 0..10 {
                    out.push(format!(
                        "INFO: [Vivado 12-3200] Streaming batch {i} line {j}"
                    ));
                }
                drop(out);
                shell.output_panel.update(cx, |_, cx| cx.notify());
            });
        });
        report_stats("output_panel_streaming_append_10_lines", stream_stats);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_simulation_waveform_hover_pan_zoom(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let wave = synthetic_waveform(100, 4_000);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let sim_panel = shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
            let mut entry = TestEntry::from_report(TestReport {
                file: project_path.with_file_name("test_bench.py"),
                name: "stress_waveform".to_owned(),
                kind: TestKind::Python,
                status: TestStatus::Passed,
                message: None,
                traceback: None,
                location: None,
                sim_time_ps: wave.duration_ps,
                wall_ms: 42,
                waveform: None,
                output: "PASS stress_waveform\n".to_owned(),
                target_module: Some("alchitry_top".to_owned()),
                ports: Vec::new(),
                name_map: None,
            });
            entry.waveform = WaveformLoadState::Loaded(wave.clone());
            {
                let mut sim = shell.shared.simulation.borrow_mut();
                sim.tests = vec![entry];
                sim.selected_test = Some(0);
                sim.viewport.scope_filter = SignalScopeFilter::All;
                sim.viewport.expanded_groups.insert("ports".to_owned());
                sim.viewport.duration_ps = wave.duration_ps;
                sim.viewport.fit_to_duration();
            }
            let panel = shell.open_simulation_panel(window, cx);
            panel.update(cx, |_, cx| cx.notify());
            panel
        });
        window.render_frame(cx);

        // 1. Zoomed OUT (4,000 transitions per signal across 100 signals) — hover move
        let zoomed_out_hover = measure_frames(window, cx, 3, 40, |i, _, cx| {
            shell.update(cx, |shell, cx| {
                shell.shared.simulation.borrow_mut().viewport.hover_ps =
                    Some(((i as u64) * 500_000) % wave.duration_ps);
                sim_panel.update(cx, |_, cx| cx.notify());
            });
        });
        report_stats("sim_waveform_100x4000_zoomed_out_hover", zoomed_out_hover);

        // 2. Zoomed IN (~40 visible bus segments per row across 100 signals) — pan/zoom
        shell.update(cx, |shell, cx| {
            let mut sim = shell.shared.simulation.borrow_mut();
            sim.viewport.view_start_ps = 0.0;
            sim.viewport.view_end_ps = 400_000.0; // 40 transitions visible
            drop(sim);
            sim_panel.update(cx, |_, cx| cx.notify());
        });
        window.render_frame(cx);

        let zoomed_in_pan = measure_frames(window, cx, 3, 40, |i, _, cx| {
            shell.update(cx, |shell, cx| {
                let mut sim = shell.shared.simulation.borrow_mut();
                let start = (i as f64) * 2_500.0;
                sim.viewport.view_start_ps = start;
                sim.viewport.view_end_ps = start + 400_000.0;
                drop(sim);
                sim_panel.update(cx, |_, cx| cx.notify());
            });
        });
        report_stats("sim_waveform_100x4000_zoomed_in_pan", zoomed_in_pan);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_board_simulation_all_leds_and_7seg(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let binding = BoardBinding {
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
        };
        let snapshot = BoardSnapshot {
            running: true,
            rate_hz: 100_000_000.0,
            total_cycles: 1_000_000,
            leds: [1.0; 8],
            io: Some(IoSnapshot {
                leds: [[1.0; 8]; 3],
                segments: [[0.85; 8]; 4],
            }),
            uart_rx_bytes: Vec::new(),
            active_capture: None,
            last_capture: None,
            crashed: None,
        };

        let panel = shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            let weak_shell = cx.entity().downgrade();
            let panel = cx.new(|cx| {
                BoardSimulationPanel::for_test(binding, snapshot.clone(), weak_shell, window, cx)
            });
            shell.attach_board_simulation_panel(panel.clone(), window, cx);
            panel
        });
        window.render_frame(cx);

        let stats = measure_frames(window, cx, 5, 60, |i, _, cx| {
            panel.update(cx, |_, cx| {
                let _ = i;
                cx.notify();
            });
        });
        report_stats("board_sim_au_io_all_32_leds_32_7segs", stats);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_hardware_debugger_capture_hover_pan(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "hardware-debugger", cx);
        fast_click(window, "dbg-tab-capture", cx);
        let panel = shell.read(cx).hardware_debuggers[0].clone();

        // Build a 16-signal (128-bit total) manifest + 2,048-sample capture and expand 4 buses into bits
        let names: Vec<String> = (0..16).map(|idx| format!("mod_a.bus_{idx:02}")).collect();
        let specs: Vec<(&str, u32)> = names.iter().map(|s| (s.as_str(), 8)).collect();
        let signals = manifest_signals_from_specs(&specs);
        let manifest = DebugManifest {
            schema_hash: 0x1234_5678,
            board: "Au V2".to_owned(),
            profile: ResolvedDebugProfile::Full,
            transport: DebugTransportChoice::Jtag,
            probe_width: 128,
            capture_width: 128,
            ram_width: 128,
            ram_depth: 2048,
            page_words: 16,
            jtag_chain: 4,
            clock_signal: "clk".to_owned(),
            clock_freq_hz: Some(100_000_000),
            signals,
        };
        let samples: Vec<DecodedSample> = (0..2048u64)
            .map(|cyc| DecodedSample {
                cycle: cyc,
                words: (0..4)
                    .map(|w| ((cyc.wrapping_mul(17) + w as u64 * 31) & 0xFFFF_FFFF) as u32)
                    .collect(),
            })
            .collect();
        let capture = DecodedCapture {
            probe_width: 128,
            samples,
            trigger_index: Some(512),
            wrapped: false,
            total_samples: 2048,
            dropped_cycles: 0,
        };

        panel.update(cx, |panel, cx| {
            panel.state.load_manifest_preview(manifest);
            panel.state.apply_decoded_capture(&capture);
            for idx in 0..4 {
                panel
                    .expanded_capture_signals
                    .insert(format!("mod_a.bus_{idx:02}"));
            }
            panel.sync_viewport_for_capture(false, true);
            // Zoom to ~40 cycles visible
            panel.waveform_viewport.borrow_mut().view_start_ps = 0.0;
            panel.waveform_viewport.borrow_mut().view_end_ps = 400_000.0;
            cx.notify();
        });
        window.render_frame(cx);

        let stats = measure_frames(window, cx, 3, 40, |i, _, cx| {
            panel.update(cx, |panel, cx| {
                let mut vp = panel.waveform_viewport.borrow_mut();
                let start = (i as f64) * 5_000.0;
                vp.view_start_ps = start;
                vp.view_end_ps = start + 400_000.0;
                vp.hover_ps = Some(start as u64 + 120_000);
                drop(vp);
                cx.notify();
            });
        });
        report_stats("hw_debugger_capture_16x8b_4expanded_pan", stats);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_register_interface_live_graphs(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "register-interface", cx);
        let panel = shell.read(cx).register_interfaces[0].clone();

        // Populate 6 watched registers with 15,000 samples each and graphs open
        panel.update(cx, |panel, cx| {
            for addr in 0..6u32 {
                panel.add_register(addr, window, cx);
            }
            for (idx, row) in panel.rows.iter_mut().enumerate() {
                row.watching = true;
                row.show_graph = true;
                let mut data = row.graph_data.borrow_mut();
                for s in 0..15_000 {
                    let t = s as f64 * 0.001;
                    let val = ((t * (2.0 + idx as f64)).sin() * 1000.0) as i32;
                    data.push(t, val);
                }
            }
            let mut link = panel.graph_link.borrow_mut();
            link.x_offset = 0.0;
            link.x_scale = 60.0; // Entire 15s window visible (~15,000 points per graph!)
            drop(link);
            cx.notify();
        });
        window.render_frame(cx);

        let stats = measure_frames(window, cx, 3, 30, |i, _, cx| {
            panel.update(cx, |panel, cx| {
                let t = 15.0 + i as f64 * 0.01;
                for (idx, row) in panel.rows.iter().enumerate() {
                    row.graph_data
                        .borrow_mut()
                        .push(t, ((t * (2.0 + idx as f64)).sin() * 1000.0) as i32);
                }
                cx.notify();
            });
        });
        report_stats("register_interface_6graphs_x_15k_pts", stats);
    })
    .unwrap();
}

#[gpui_kit::test]
#[ignore = "performance benchmark; run explicitly with --release -- --ignored --nocapture"]
fn perf_bench_pin_planner_scroll(cx: &mut TestAppContext) {
    let (_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        fast_click(window, "pin-planner", cx);
        window.render_frame(cx);

        let map_bounds = window
            .try_find("pin-planner-map-pane")
            .expect("pin planner map pane")
            .bounds();
        let center = map_bounds.center();

        let stats = measure_frames(window, cx, 5, 60, |i, window, cx| {
            let dy = if i % 20 < 10 { -3.0 } else { 3.0 };
            window.dispatch_event(
                InputEvent::to_platform_input(ScrollEvent {
                    position: center,
                    delta: ScrollDelta::Lines(point(0.0, dy)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                InputEvent::to_platform_input(MouseMoveEvent {
                    position: point(center.x + px((i % 20) as f32), center.y),
                    pressed_button: None,
                    modifiers: window.modifiers(),
                }),
                cx,
            );
        });
        report_stats("pin_planner_scroll_and_hover", stats);
    })
    .unwrap();
}
