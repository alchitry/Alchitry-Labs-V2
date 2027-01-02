use alchitry_interface::debugger::{
    CAP_FLEX_POW2, CAP_PRETRIGGER, CAP_RLE_WORD, CAP_STREAMING, CaptureState, CoreInfo, CoreStatus,
    DecodedCapture, DecodedSample, PROTOCOL_VERSION, TriggerRule,
};
use alchitry_project::{
    DebugConfig, DebugManifest, DebugProbeSignal, DebugRleMode, FlexibleBufferMode,
};
use alchitry_waveform::ValueRadix;
use gpui_kit::{
    AppContext, Focusable, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::debugger::state::manifest_signals_from_specs,
    services::{
        board_connections::BoardConnections,
        settings::{SavedPane, SavedTab},
    },
    ui_tests::support::{fast_click, fast_press, open_project_for_ui_test, project, workspace},
};

#[gpui_kit::test]
fn hardware_debugger_redesigned_setup_and_embedded_capture_waveform(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    let layout = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            assert!(shell.read(cx).hardware_debuggers.is_empty());
            assert!(!shell.read(cx).shared.hardware_debugger_enabled.get());

            // Clicking the toolbar button opens the singleton Hardware Debugger tab.
            fast_click(window, "hardware-debugger", cx);
            assert_eq!(shell.read(cx).hardware_debuggers.len(), 1);
            assert!(window.try_find("hardware-debugger-panel").is_some());

            // Clicking again focuses the existing singleton instead of opening duplicates.
            fast_click(window, "hardware-debugger", cx);
            assert_eq!(shell.read(cx).hardware_debuggers.len(), 1);

            // Layout capture includes SavedTab::HardwareDebugger.
            let layout = shell
                .read(cx)
                .capture_editor_layout(cx)
                .expect("captured layout");
            let SavedPane::Tabs { tabs, .. } = &layout.center else {
                panic!("expected single tab group, got {:?}", layout.center);
            };
            assert!(tabs.contains(&SavedTab::HardwareDebugger));

            // Probe Setup tab is active initially when no manifest exists yet.
            // Main toolbar must NOT contain board connection or trigger buttons.
            assert!(window.try_find("dbg-device-picker").is_none());
            assert!(window.try_find("dbg-arm-capture").is_none());
            assert!(window.try_find("dbg-force-trigger").is_none());
            assert!(window.try_find("dbg-tr-slider").is_none());

            // Probe Setup has split panes, design-signal clock picker (with no manual frequency
            // text box), single-select RAM depth dropdown, independent Buffer & RLE MultiSliders,
            // and live estimated resource usage badge.
            assert!(window.try_find("dbg-setup-signals-pane").is_some());
            assert!(window.try_find("dbg-setup-selected-pane").is_some());
            assert!(window.try_find("dbg-clock-picker").is_some());
            assert!(window.try_find("dbg-freq-input").is_none());
            assert!(window.try_find("dbg-ram-depth-picker").is_some());
            assert!(window.try_find("dbg-include-in-build").is_some());
            assert!(window.try_find("dbg-buf-slider").is_some());
            assert!(window.try_find("dbg-rle-slider").is_some());
            assert!(window.try_find("dbg-resource-estimate").is_some());
            assert!(window.try_find("dbg-prof-slider").is_none());

            // Select RAM depth from the single-select dropdown.
            fast_click(window, "dbg-ram-depth-picker", cx);
            let ram_item = window.find_by_label("2048 words");
            fast_click(window, ram_item.path().last().unwrap().clone(), cx);
            layout
        })
        .unwrap();
    // Flush `DismissEvent` effects so the RAM depth PopupMenu closes before clicking next controls.
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("popup-menu").is_none());

            // Rich searchable Clock picker popover lists detected clocks and 1-bit design signals.
            fast_click(window, "dbg-clock-picker", cx);
            assert!(window.try_find("dbg-clock-popover").is_some());
            assert!(window.try_find("dbg-clock-search").is_some());
            assert!(window.try_find(("dbg-clock-option", 0usize)).is_some());
            fast_click(window, ("dbg-clock-option", 0usize), cx);
            assert!(window.try_find("dbg-clock-popover").is_none());

            // Independently select Buffer=Byte and RLE=Byte via the two MultiSliders.
            fast_click(window, "dbg-buf-byte", cx);
            fast_click(window, "dbg-rle-byte", cx);
            // Switch back to Pow2 + Word to verify independent selection persistence.
            fast_click(window, "dbg-buf-pow2", cx);
            fast_click(window, "dbg-rle-word", cx);
            assert!(window.try_find(("dbg-tree-node", 0usize)).is_some());
            assert!(window.try_find(("dbg-signal-row", 0usize)).is_some());

            // Clicking the top-level module node collapses and re-expands it cleanly.
            fast_click(window, ("dbg-tree-node", 0usize), cx);
            assert!(window.try_find(("dbg-signal-row", 0usize)).is_none());

            fast_click(window, ("dbg-tree-node", 0usize), cx);
            assert!(window.try_find(("dbg-signal-row", 0usize)).is_some());

            // Checking a signal adds it to Selected Probes, enables debugger builds, and highlights
            // the main toolbar debug icon. Radix controls must NOT appear in Probe Setup.
            fast_click(window, ("dbg-signal-check", 0usize), cx);
            assert!(shell.read(cx).shared.hardware_debugger_enabled.get());
            assert!(window.try_find(("dbg-cfg-radix", 0usize)).is_none());
            let saved_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(saved_cfg.enabled);
            assert_eq!(saved_cfg.flex_buffer, FlexibleBufferMode::PowerOfTwo);
            assert_eq!(saved_cfg.rle_mode, DebugRleMode::Word);
            assert_eq!(saved_cfg.ram_depth, 2048);
            assert_eq!(saved_cfg.domains.len(), 1);
            assert_eq!(saved_cfg.domains[0].signals.len(), 1);

            // Toggling Include in Build off updates both debug.json and toolbar highlight state.
            fast_click(window, "dbg-include-in-build", cx);
            assert!(!shell.read(cx).shared.hardware_debugger_enabled.get());
            let disabled_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(!disabled_cfg.enabled);

            // Re-enable Include in Build.
            fast_click(window, "dbg-include-in-build", cx);
            assert!(shell.read(cx).shared.hardware_debugger_enabled.get());

            // Unchecking removes the probe cleanly, and checking again re-adds it.
            fast_click(window, ("dbg-signal-check", 0usize), cx);
            let unchecked_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(unchecked_cfg.domains[0].signals.is_empty());

            fast_click(window, ("dbg-signal-check", 0usize), cx);
            let rechecked_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert_eq!(rechecked_cfg.domains[0].signals.len(), 1);
            assert!(
                rechecked_cfg.domains[0].signals[0].triggerable,
                "newly added probe must default to triggerable"
            );

            // Toggle per-signal trigger off/on and verify bulk Clear Triggers / Trigger All buttons.
            fast_click(window, ("dbg-cfg-trig", 0usize), cx);
            let toggled_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(!toggled_cfg.domains[0].signals[0].triggerable);

            fast_click(window, "dbg-trigger-all-probes", cx);
            let all_trig_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(all_trig_cfg.domains[0].signals[0].triggerable);

            fast_click(window, "dbg-clear-all-triggers", cx);
            let cleared_trig_cfg =
                DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(!cleared_trig_cfg.domains[0].signals[0].triggerable);

            fast_click(window, "dbg-trigger-all-probes", cx);

            // Toggle optional hardware feature flags (default false) via the Options bar and verify persistence.
            assert!(!cleared_trig_cfg.enable_streaming);
            assert!(!cleared_trig_cfg.enable_decimation);
            assert!(!cleared_trig_cfg.enable_holdoff);
            assert!(window.try_find("dbg-setup-options-bar").is_some());
            fast_click(window, "dbg-opt-streaming", cx);
            fast_click(window, "dbg-opt-decimation", cx);
            fast_click(window, "dbg-opt-holdoff", cx);
            let opts_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(opts_cfg.enable_streaming);
            assert!(opts_cfg.enable_decimation);
            assert!(opts_cfg.enable_holdoff);

            // Verify Byte-Exact >128b warning and >256b error notices in Selected Probes header.
            let panel = shell.read(cx).hardware_debuggers[0].clone();
            panel.update(cx, |panel, cx| {
                panel.config.flex_buffer = FlexibleBufferMode::ByteExact;
                panel.config.rle_mode = DebugRleMode::Byte;
                panel.config.domains[0].signals = vec![DebugProbeSignal {
                    path: "wide_a".into(),
                    width: Some(130),
                    radix: None,
                    triggerable: true,
                }];
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("dbg-probe-limit-warning").is_some());
            assert!(window.try_find("dbg-probe-limit-error").is_none());

            panel.update(cx, |panel, cx| {
                panel.config.domains[0].signals.push(DebugProbeSignal {
                    path: "wide_b".into(),
                    width: Some(130),
                    radix: None,
                    triggerable: true,
                });
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("dbg-probe-limit-error").is_some());
            assert!(window.try_find("dbg-probe-limit-warning").is_none());

            // Switch to Capture tab: unified toolbar swaps to board connection & trigger controls
            // with NO separate Stop button (Arm/Start Stream toggles to Cancel/Stop) and keeps
            // the exact same height as Probe Setup across both default and elevated UI scales.
            let setup_toolbar_bounds = window.find("hardware-debugger-toolbar").bounds();
            let setup_toolbar_height = f32::from(setup_toolbar_bounds.size.height);
            // Primary Probe Setup controls use full-sized (Medium) height rather than compact/small,
            // and fit cleanly at 1.0x (1400px window) without horizontal overflow.
            let setup_scroll_max_x_default = f32::from(
                shell.read(cx).hardware_debuggers[0]
                    .read(cx)
                    .setup_toolbar_scroll
                    .scroll_handle()
                    .max_offset()
                    .x,
            );
            assert!(
                setup_scroll_max_x_default <= 0.5,
                "Probe Setup toolbar should fit at default 1400px width without horizontal overflow (got {setup_scroll_max_x_default})"
            );
            let signals_pane_bounds = window.find("dbg-setup-signals-pane").bounds();
            let collapse_bounds = window.find("dbg-tree-collapse-all").bounds();
            assert!(
                collapse_bounds.left() >= signals_pane_bounds.left()
                    && collapse_bounds.right() <= signals_pane_bounds.right(),
                "Collapse All button must fit inside Project Signals pane without clipping"
            );
            for id in [
                "dbg-include-in-build",
                "dbg-clock-picker",
                "dbg-ram-depth-picker",
                "dbg-build-project",
            ] {
                let bounds = window.find(id).bounds();
                let h = f32::from(bounds.size.height);
                assert!(
                    h >= 28.0
                        && bounds.top() >= setup_toolbar_bounds.top()
                        && bounds.bottom() <= setup_toolbar_bounds.bottom(),
                    "{id} should be full-sized and fit inside the toolbar (got {h}px)"
                );
            }
            let setup_include_bounds = window.find("dbg-include-in-build").bounds();
            let setup_tab_bounds = window.find("dbg-tab-slider").bounds();
            assert!(
                setup_include_bounds.right() <= setup_tab_bounds.left(),
                "Include in Build toggle should sit to the left of the Probe Setup/Capture slider"
            );
            fast_click(window, "dbg-tab-capture", cx);
            let capture_toolbar_bounds = window.find("hardware-debugger-toolbar").bounds();
            let capture_toolbar_height = f32::from(capture_toolbar_bounds.size.height);
            assert!(
                (setup_toolbar_height - capture_toolbar_height).abs() < 0.5,
                "toolbar height must stay identical across Probe Setup ({setup_toolbar_height}px) and Capture ({capture_toolbar_height}px)"
            );
            let capture_include_bounds = window.find("dbg-include-in-build").bounds();
            let capture_tab_bounds = window.find("dbg-tab-slider").bounds();
            assert!(
                (f32::from(setup_tab_bounds.origin.x) - f32::from(capture_tab_bounds.origin.x))
                    .abs()
                    < 0.5
                    && (f32::from(setup_tab_bounds.origin.y)
                        - f32::from(capture_tab_bounds.origin.y))
                    .abs()
                        < 0.5,
                "Probe Setup/Capture slider must not shift when toggled (setup={setup_tab_bounds:?}, capture={capture_tab_bounds:?})"
            );
            assert!(
                (f32::from(setup_include_bounds.origin.x)
                    - f32::from(capture_include_bounds.origin.x))
                .abs()
                    < 0.5
                    && capture_include_bounds.right() <= capture_tab_bounds.left(),
                "Include in Build toggle must remain in place to the left of the slider on Capture"
            );
            let picker_bounds = window.find("dbg-device-picker").bounds();
            assert!(
                picker_bounds.top() >= capture_toolbar_bounds.top()
                    && picker_bounds.bottom() <= capture_toolbar_bounds.bottom(),
                "BoardConnectionControls must fit vertically inside the toolbar without clipping"
            );
            for id in ["dbg-arm-capture", "dbg-force-trigger"] {
                let bounds = window.find(id).bounds();
                let h = f32::from(bounds.size.height);
                assert!(
                    h >= 28.0
                        && bounds.top() >= capture_toolbar_bounds.top()
                        && bounds.bottom() <= capture_toolbar_bounds.bottom(),
                    "{id} should be full-sized and fit inside the toolbar (got {h}px)"
                );
            }
            let pre_trig_h = f32::from(window.find("dbg-pre-trigger-picker").bounds().size.height);
            assert!(
                (24.0..=30.0).contains(&pre_trig_h),
                "dbg-pre-trigger-picker should use small height (got {pre_trig_h}px)"
            );

            // Verify elevated UI scale (1.25x -> 22.5px rem) genuinely scales both toolbars
            // identically without clipping medium buttons, wraps Project Signals cleanly,
            // and activates horizontal scrolling when the toolbar overflows.
            let mut scaled_theme = crate::theme::LabsTheme::dark();
            scaled_theme.ui_scale = 1.25;
            scaled_theme.apply(cx);
            window.render_frame(cx);
            let scaled_capture_bounds = window.find("hardware-debugger-toolbar").bounds();
            assert!(
                f32::from(scaled_capture_bounds.size.height) > capture_toolbar_height + 4.0,
                "1.25x UI scale must visibly increase toolbar height"
            );
            let scaled_picker_bounds = window.find("dbg-device-picker").bounds();
            assert!(
                scaled_picker_bounds.top() >= scaled_capture_bounds.top()
                    && scaled_picker_bounds.bottom() <= scaled_capture_bounds.bottom(),
                "toolbar must scale with rem_size so controls do not clip at 1.25x"
            );
            fast_click(window, "dbg-tab-setup", cx);
            let scaled_setup_height = f32::from(
                window
                    .find("hardware-debugger-toolbar")
                    .bounds()
                    .size
                    .height,
            );
            assert!(
                (scaled_setup_height - f32::from(scaled_capture_bounds.size.height)).abs() < 0.5,
                "toolbar height must match across tabs at 1.25x scale"
            );
            let scaled_signals_pane = window.find("dbg-setup-signals-pane").bounds();
            let scaled_collapse = window.find("dbg-tree-collapse-all").bounds();
            assert!(
                scaled_collapse.left() >= scaled_signals_pane.left()
                    && scaled_collapse.right() <= scaled_signals_pane.right(),
                "Collapse All must wrap cleanly inside Project Signals pane at 1.25x scale"
            );
            let setup_scroll_max_x = f32::from(
                panel
                    .read(cx)
                    .setup_toolbar_scroll
                    .scroll_handle()
                    .max_offset()
                    .x,
            );
            assert!(
                setup_scroll_max_x > 0.0,
                "overflowing toolbar at 1.25x must have non-zero horizontal scroll range (got {setup_scroll_max_x})"
            );
            // Restore default 1.0x UI scale and switch back to Capture tab.
            crate::theme::LabsTheme::dark().apply(cx);
            window.render_frame(cx);
            fast_click(window, "dbg-tab-capture", cx);
            assert!(
                window
                    .within("hardware-debugger-toolbar")
                    .try_find("dbg-device-picker")
                    .is_some()
            );
            assert!(
                window
                    .within("hardware-debugger-toolbar")
                    .try_find("dbg-arm-capture")
                    .is_some()
            );
            assert!(
                window
                    .within("hardware-debugger-toolbar")
                    .try_find("dbg-force-trigger")
                    .is_some()
            );
            assert!(window.try_find("dbg-stop-capture").is_none());
            assert!(
                window
                    .within("hardware-debugger-toolbar")
                    .try_find("dbg-include-in-build")
                    .is_some()
            );
        })
        .unwrap();

    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[alchitry_boards::Board::Au], cx);
    });
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "dbg-device-picker", cx);
        assert!(window.find_all_by_label("Alchitry Au · 1").len() >= 2);
        assert!(window.try_find_by_label("Refresh").is_none());
        fast_click(window, "dbg-device-picker", cx);

        let panel = shell.read(cx).hardware_debuggers[0].clone();
        panel.update(cx, |panel, cx| {
            let sigs = manifest_signals_from_specs(&[("a", 1), ("bus", 8)]);
            let caps = CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_PRETRIGGER;
            let manifest = DebugManifest {
                schema_hash: 0x1234_5678,
                board: "Au".into(),
                flex_buffer: FlexibleBufferMode::PowerOfTwo,
                rle_mode: DebugRleMode::Word,
                transport: alchitry_project::DebugTransportChoice::Jtag,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                ram_width: 24,
                ram_depth: 1024,
                page_words: 0,
                capabilities: caps,
                jtag_chain: 4,
                clock_signal: "clk".into(),
                clock_freq_hz: Some(100_000_000),
                signals: sigs,
            };
            let info = CoreInfo {
                protocol_version: PROTOCOL_VERSION,
                schema_hash: 0x1234_5678,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                ram_width: 24,
                ram_depth: 1024,
                page_words: 0,
                capabilities: caps,
            };
            panel.state.attach(info, Some(manifest));
            assert_eq!(panel.state.effective_uncompressed_depth(), 1024);

            // Disabling the 8-bit bus leaves 1 active bit (bucket 1 of 16 -> 16x depth).
            panel.state.toggle_signal_enabled(1);
            assert_eq!(panel.state.effective_uncompressed_depth(), 16_384);
            panel.state.toggle_signal_enabled(1);
            assert_eq!(panel.state.effective_uncompressed_depth(), 1024);

            let capture = DecodedCapture {
                probe_width: 16,
                samples: vec![
                    DecodedSample {
                        cycle: 0,
                        words: vec![0x0155],
                    },
                    DecodedSample {
                        cycle: 1,
                        words: vec![0x00AA],
                    },
                    DecodedSample {
                        cycle: 2,
                        words: vec![0x01FF],
                    },
                ],
                trigger_index: Some(1),
                wrapped: false,
                total_samples: 3,
                dropped_cycles: 0,
                overflow_gaps: Vec::new(),
            };
            let had_waveform = panel.state.last_waveform.is_some();
            panel.state.apply_decoded_capture(&capture);
            // First streaming update (no prior waveform) must fit duration and initialize cursor.
            panel.sync_viewport_for_capture(true, had_waveform);
            assert!(panel.waveform_viewport.borrow().cursor_ps.is_some());
            // While fitted to the full span, subsequent streaming updates auto-expand to show growing duration.
            let grown_capture = DecodedCapture {
                probe_width: 16,
                samples: vec![
                    DecodedSample {
                        cycle: 0,
                        words: vec![0x0003],
                    },
                    DecodedSample {
                        cycle: 999_999_999,
                        words: vec![0x0003],
                    },
                ],
                trigger_index: None,
                wrapped: false,
                total_samples: 1_000_000_000,
                dropped_cycles: 0,
                overflow_gaps: Vec::new(),
            };
            panel.state.apply_decoded_capture(&grown_capture);
            panel.sync_viewport_for_capture(true, true);
            assert_eq!(
                panel.waveform_viewport.borrow().end_time_ps,
                10_000_000_000_000
            );
            assert!(
                panel.waveform_viewport.borrow().view_end_ps >= 10_000_000_000_000.0,
                "fitted streaming viewport must auto-follow growing 10s duration"
            );
            // Restore original capture, zoom in, and verify subsequent streaming updates preserve user zoom/pan.
            panel.state.apply_decoded_capture(&capture);
            panel.sync_viewport_for_capture(false, true);
            panel.waveform_viewport.borrow_mut().zoom_around(0.5, 0.5);
            let zoomed_start = panel.waveform_viewport.borrow().view_start_ps;
            let zoomed_end = panel.waveform_viewport.borrow().view_end_ps;
            panel.sync_viewport_for_capture(true, true);
            assert!(
                (panel.waveform_viewport.borrow().view_start_ps - zoomed_start).abs() < 1e-6
                    && (panel.waveform_viewport.borrow().view_end_ps - zoomed_end).abs() < 1e-6
            );
            // Fresh triggered capture resets viewport cleanly.
            panel.sync_viewport_for_capture(false, true);
            cx.notify();
        });

        window.render_frame(cx);
        // Captured waveform renders inside Capture without opening a separate Simulation tab!
        assert!(shell.read(cx).simulation_panels.is_empty());
        assert!(window.try_find("dbg-capture-waveform-pane").is_some());
        assert!(window.try_find("dbg-waveform-empty-overlay").is_none());
        assert!(window.try_find("dbg-clock-freq-warning").is_none());

        // When clock frequency could not be determined by the build, Capture shows a warning
        // banner and keeps the previously captured 100 MHz waveform in wall-clock units until
        // a new capture runs in cycle mode.
        panel.update(cx, |panel, cx| {
            if let Some(manifest) = panel.state.manifest.as_mut() {
                manifest.clock_freq_hz = None;
            }
            cx.notify();
        });
        window.render_frame(cx);
        assert!(panel.read(cx).state.is_cycle_mode());
        assert!(!panel.read(cx).state.last_waveform_cycle_mode);
        assert!(window.try_find("dbg-clock-freq-warning").is_some());

        // A capture taken with unknown frequency switches the rendered waveform to cycle mode.
        panel.update(cx, |panel, cx| {
            let capture = DecodedCapture {
                probe_width: 16,
                samples: vec![
                    DecodedSample {
                        cycle: 0,
                        words: vec![0x0155],
                    },
                    DecodedSample {
                        cycle: 1,
                        words: vec![0x00AA],
                    },
                ],
                trigger_index: Some(1),
                wrapped: false,
                total_samples: 2,
                dropped_cycles: 0,
                overflow_gaps: Vec::new(),
            };
            panel.state.apply_decoded_capture(&capture);
            panel.sync_viewport_for_capture(false, true);
            cx.notify();
        });
        window.render_frame(cx);
        assert!(panel.read(cx).state.last_waveform_cycle_mode);
        assert_eq!(
            panel
                .read(cx)
                .state
                .last_waveform
                .as_ref()
                .and_then(|w| w.trigger_marker.as_ref())
                .map(|m| m.time_ps),
            Some(1)
        );

        // Arm/Start Stream toggles to Cancel (armed) and Stop (streaming) without a separate Stop button.
        panel.update(cx, |panel, cx| {
            panel.live_status = Some(CoreStatus {
                state: CaptureState::Armed,
                wrapped: false,
                overflow_seen: false,
                has_data: false,
                write_ptr: 0,
                sample_count: 0,
                trigger_pos: 0,
                dropped_cycles: 0,
            });
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find_by_label("Cancel").is_some());
        assert!(window.try_find("dbg-stop-capture").is_none());

        panel.update(cx, |panel, cx| {
            if let Some(status) = panel.live_status.as_mut() {
                status.state = CaptureState::Streaming;
            }
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find_by_label("Stop").is_some());
        assert!(window.try_find("dbg-stop-capture").is_none());

        panel.update(cx, |panel, cx| {
            panel.live_status = None;
            cx.notify();
        });
        window.render_frame(cx);

        // Radix dropdown uses "Dec" (not "Uint"/"Int"), with independent Signed (±) and Analog (∿) toggles.
        assert!(window.try_find(("dbg-radix", 1usize)).is_some());
        fast_click(window, ("dbg-radix", 1usize), cx);
        let dec_item = window.find_by_label("Dec");
        fast_click(window, dec_item.path().last().unwrap().clone(), cx);
        assert_eq!(panel.read(cx).state.rows[1].radix, ValueRadix::UnsignedDec);
        assert!(!panel.read(cx).state.rows[1].signed);
        assert!(!panel.read(cx).state.rows[1].analog);

        fast_click(window, ("dbg-signed", 1usize), cx);
        assert!(panel.read(cx).state.rows[1].signed);
        assert_eq!(
            panel.read(cx).state.rows[1].effective_value_radix(),
            ValueRadix::SignedDec
        );

        fast_click(window, ("dbg-analog", 1usize), cx);
        assert!(panel.read(cx).state.rows[1].analog);
        assert_eq!(
            panel.read(cx).state.rows[1].effective_value_radix(),
            ValueRadix::SignedDec
        );
        assert_eq!(
            panel.read(cx).state.rows[1].effective_canvas_radix(),
            ValueRadix::Analog
        );

        // Clicking a multi-bit row's Trig summary expands individual bits so per-bit triggers can be set.
        assert!(window.try_find(("dbg-row-expand", 0usize)).is_none()); // 1-bit `a`
        assert!(window.try_find(("dbg-row-expand", 1usize)).is_some()); // 8-bit `bus`
        let bit0_id = 1u64 << 16;
        let bit7_id = (1u64 << 16) | 7;
        assert!(window.try_find(("dbg-bit-row", bit0_id)).is_none());
        fast_click(window, ("dbg-trig", 1usize), cx);
        assert!(window.try_find(("dbg-bit-row", bit0_id)).is_some());
        assert!(window.try_find(("dbg-bit-row", bit7_id)).is_some());

        // Set per-bit trigger on `bus[0]` (DontCare -> Low -> High -> Rising) and verify hardware rules.
        fast_click(window, ("dbg-bit-trig", bit0_id), cx);
        fast_click(window, ("dbg-bit-trig", bit0_id), cx);
        fast_click(window, ("dbg-bit-trig", bit0_id), cx);
        let rules = panel.read(cx).state.build_trigger_rules();
        assert_eq!(rules[1], TriggerRule::Rising); // bus.lsb == 1, bit 0 => hardware bit 1
        assert_eq!(rules[2], TriggerRule::DontCare);

        // Clicking an individual bit row selects that bit for edge navigation.
        fast_click(window, ("dbg-bit-row", bit0_id), cx);
        assert_eq!(
            panel.read(cx).selected_capture_row,
            Some(crate::panels::debugger::CaptureRowKey::Bit {
                path: "bus".to_owned(),
                bit: 0,
            })
        );
        // Edge navigation on `bus[0]` (0x55 bit 0 = 1 at cyc 0 -> 0xAA bit 0 = 0 at cyc 1)
        // jumps directly between bit 0's edges.
        panel.update(cx, |panel, cx| {
            panel.waveform_viewport.borrow_mut().cursor_ps = Some(0);
            cx.notify();
        });
        window.render_frame(cx);
        fast_click(window, "dbg-wave-next-edge", cx);
        assert_eq!(panel.read(cx).waveform_viewport.borrow().cursor_ps, Some(1));
        fast_click(window, "dbg-wave-prev-edge", cx);
        assert_eq!(panel.read(cx).waveform_viewport.borrow().cursor_ps, Some(0));

        // Collapsing hides the bit rows again.
        fast_click(window, ("dbg-row-expand", 1usize), cx);
        assert!(window.try_find(("dbg-bit-row", bit0_id)).is_none());

        // Reconnecting after a bitstream load must NOT panic with a re-entrant entity update.
        {
            use crate::panels::debugger::PausedForLoad;
            use crate::services::board_connections::{BoardSnapshot, ConnectedBoard};
            use alchitry_boards::Board;
            use alchitry_interface::UsbBackend;

            let present_snap = BoardSnapshot::from_connected_boards(
                vec![ConnectedBoard::new(Board::Au, 0)],
                UsbBackend::LibUsb,
                1,
            );
            panel.update(cx, |panel, cx| {
                panel.finish_reconnect_after_load(
                    PausedForLoad {
                        board: Board::Au,
                        device_index: 0,
                    },
                    &present_snap,
                    window,
                    cx,
                );
            });
            assert_eq!(
                panel.read(cx).state.status_message,
                "Connecting to Alchitry Au…"
            );
            assert!(panel.read(cx).last_error.is_none());
            panel.update(cx, |panel, cx| {
                panel.disconnect(None, cx);
            });
            window.render_frame(cx);

            // Missing board after load reports a clear reconnect error without panicking.
            let empty_snap = BoardSnapshot::from_connected_boards(vec![], UsbBackend::LibUsb, 2);
            panel.update(cx, |panel, cx| {
                panel.finish_reconnect_after_load(
                    PausedForLoad {
                        board: Board::Au,
                        device_index: 0,
                    },
                    &empty_snap,
                    window,
                    cx,
                );
            });
            window.render_frame(cx);
            assert_eq!(
                panel.read(cx).last_error.as_deref(),
                Some("Reconnect failed: Alchitry Au · 1 is no longer available")
            );
            panel.update(cx, |panel, cx| {
                panel.disconnect(None, cx);
            });
            window.render_frame(cx);
        }

        // Switching to a fresh project with no manifest must clear prior capture/manifest state
        // and return to Probe Setup instead of leaking the old project's probes and waveform.
        let (_other_dir, other_project_path) = project();
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, other_project_path, window, cx);
        });
        window.render_frame(cx);
        assert!(panel.read(cx).state.manifest.is_none());
        assert!(panel.read(cx).state.last_waveform.is_none());
        assert!(panel.read(cx).state.rows.is_empty());
        assert!(!shell.read(cx).shared.hardware_debugger_enabled.get());
        // Focus the Hardware Debugger tab again (opening the new project activated its source tab)
        // and confirm it reset to Probe Setup rather than showing the old project's Capture view.
        fast_click(window, "hardware-debugger", cx);
        assert!(window.try_find("dbg-setup-signals-pane").is_some());

        // Close and restore layout preserves Hardware Debugger tab.
        let panel_id = shell.read(cx).hardware_debuggers[0].entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_hardware_debugger(panel_id, window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).hardware_debuggers.is_empty());

        let restored = shell.update(cx, |shell, cx| {
            shell.restore_editor_layout(&layout, window, cx)
        });
        assert!(restored);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).hardware_debuggers.len(), 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn editor_context_menu_adds_unambiguous_and_ambiguous_signals_to_debugger(cx: &mut TestAppContext) {
    use std::fs;

    use crate::{
        ui_tests::support::TestDirectory,
        workspace::actions::{AddDebuggerProbeSignals, RemoveDebuggerProbeSignals},
    };

    const CHILD_SRC: &str = "\
module child (
    input clk,
    output out[8]
) {
    .clk(clk) {
        dff cnt[8]
    }
    always {
        cnt.d = cnt.q + 1
        out = cnt.q
    }
}
";
    const SOLO_SRC: &str = "\
module solo (
    input clk,
    output z[8]
) {
    .clk(clk) {
        dff reg_s[8]
    }
    always {
        reg_s.d = reg_s.q + 1
        z = reg_s.q
    }
}
";
    const TOP_SRC: &str = "\
module alchitry_top (
    input clk,
    output led[8]
) {
    const LIMIT = 8
    sig bus[8]
    .clk(clk) {
        child c1
        child c2
        solo u_solo
    }
    always {
        bus = c1.out ^ c2.out ^ u_solo.z + LIMIT
        led = bus
    }
}
";

    let directory = TestDirectory::new();
    let source_dir = directory.0.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("alchitry_top.luc"), TOP_SRC).unwrap();
    fs::write(source_dir.join("child.luc"), CHILD_SRC).unwrap();
    fs::write(source_dir.join("solo.luc"), SOLO_SRC).unwrap();
    let alp_path = directory.0.join("ProbeCtxProj.alp");
    fs::write(
        &alp_path,
        serde_json::json!({
            "project": {
                "type": "V1.3",
                "board": "Alchitry Au",
                "projectName": "ProbeCtxProj",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
                    { "file": { "type": "DiskFile", "path": "source/child.luc" }, "top": false },
                    { "file": { "type": "DiskFile", "path": "source/solo.luc" }, "top": false }
                ],
                "constraintFiles": []
            }
        })
        .to_string(),
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (top_file, child_file, solo_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path.clone(), window, cx);
            });
            window.render_frame(cx);
            let docs = shell.read(cx).shared.documents.borrow();
            let top = docs
                .iter()
                .find(|d| d.path.ends_with("alchitry_top.luc"))
                .unwrap()
                .id;
            let child = docs
                .iter()
                .find(|d| d.path.ends_with("child.luc"))
                .unwrap()
                .id;
            let solo = docs
                .iter()
                .find(|d| d.path.ends_with("solo.luc"))
                .unwrap()
                .id;
            (top, child, solo)
        })
        .unwrap();

    // Cross-platform action test: dispatching Add/Remove updates debug.json,
    // shared state, and any open HardwareDebuggerPanel.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let top_editor = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == top_file)
            .unwrap()
            .panel
            .read(cx)
            .editor
            .clone();
        window.focus(&top_editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.dispatch_action(
            Box::new(AddDebuggerProbeSignals {
                paths: vec!["led".into()],
            }),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).shared.hardware_debugger_enabled.get());
        assert!(
            shell
                .read(cx)
                .shared
                .debugger_probe_paths
                .borrow()
                .contains("led")
        );
        let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
        assert!(cfg.enabled);
        assert_eq!(cfg.domains[0].clock, "clk");
        assert_eq!(
            cfg.domains[0]
                .signals
                .iter()
                .map(|s| s.path.as_str())
                .collect::<Vec<_>>(),
            vec!["led"]
        );

        window.dispatch_action(
            Box::new(RemoveDebuggerProbeSignals {
                paths: vec!["led".into()],
            }),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
        assert!(cfg.domains[0].signals.is_empty());
        assert!(
            shell
                .read(cx)
                .shared
                .debugger_probe_paths
                .borrow()
                .is_empty()
        );
    })
    .unwrap();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        use gpui_kit::{MouseButton, test::TestEventExt};

        let right_click_at = |file: alchitry_diagnostics::FileId,
                              needle: &str,
                              within: usize,
                              cx: &mut TestAppContext| {
            let point = cx
                .update_window(window_handle.into(), |_, window, cx| {
                    shell.update(cx, |shell, cx| {
                        shell.open_file(file, window, cx);
                    });
                    window.render_frame(cx);
                    let editor = shell
                        .read(cx)
                        .editor_panels
                        .iter()
                        .find(|entry| entry.panel.read(cx).file == file)
                        .unwrap()
                        .panel
                        .read(cx)
                        .editor
                        .clone();
                    let text = editor.read(cx).value().to_string();
                    let offset = text.find(needle).expect("needle in editor") + within;
                    let range = offset..(offset + 1);
                    editor
                        .read(cx)
                        .range_to_bounds(&range)
                        .expect("signal bounds visible")
                        .center()
                })
                .unwrap();

            cx.update_window(window_handle.into(), |_, window, cx| {
                window.pointer_move(point, None, cx);
                window.pointer_down(point, MouseButton::Right, cx);
                window.pointer_up(point, MouseButton::Right, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };

        // 1. Unambiguous signal (`bus`) in top module: direct "Add to Debugger" item.
        right_click_at(top_file, "bus = c1.out", 1, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let add_item = window.find_by_label("Add to Debugger");
            fast_click(window, add_item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["bus"]
            );
        })
        .unwrap();

        // Right-clicking `bus` again exposes "Remove from Debugger" and removes it.
        right_click_at(top_file, "bus = c1.out", 1, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Add to Debugger").is_none());
            let remove_item = window.find_by_label("Remove from Debugger");
            fast_click(window, remove_item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert!(cfg.domains[0].signals.is_empty());
        })
        .unwrap();

        // 2. Non-signal (`LIMIT` constant) does NOT expose debugger probe actions.
        right_click_at(top_file, "+ LIMIT", 3, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find_by_label("Add to Debugger").is_none());
            assert!(window.try_find_by_label("Remove from Debugger").is_none());
            fast_press(window, "escape", cx);
        })
        .unwrap();
        cx.run_until_parked();

        // 3. Single-instance submodule signal (`reg_s` in `solo.luc`) resolves unambiguously.
        right_click_at(solo_file, "dff reg_s[8]", 5, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let add_item = window.find_by_label("Add to Debugger");
            fast_click(window, add_item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["u_solo.reg_s.q"]
            );
        })
        .unwrap();

        // Open the Hardware Debugger panel so subsequent editor actions also verify live sync.
        cx.update_window(window_handle.into(), |_, window, cx| {
            fast_click(window, "hardware-debugger", cx);
            assert_eq!(shell.read(cx).hardware_debuggers.len(), 1);
        })
        .unwrap();

        let click_menu_item = |label: &str, cx: &mut TestAppContext| {
            cx.update_window(window_handle.into(), |_, window, cx| {
                window.render_frame(cx);
                let center = window.find_by_label(label).bounds().center();
                window.pointer_move(center, None, cx);
                window.pointer_down(center, MouseButton::Left, cx);
                window.pointer_up(center, MouseButton::Left, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };

        // 4. Ambiguous signal (`cnt` in `child.luc`, instantiated as `c1` and `c2`):
        //    opens submenu listing "Select All (2)", "c1.cnt.q", and "c2.cnt.q".
        right_click_at(child_file, "dff cnt[8]", 5, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let submenu_trigger = window.find_by_label("Add to Debugger");
            window.pointer_move(submenu_trigger.bounds().center(), None, cx);
            window.render_frame(cx);
            assert!(window.try_find_by_label("Select All (2)").is_some());
            assert!(window.try_find_by_label("c1.cnt.q").is_some());
            assert!(window.try_find_by_label("c2.cnt.q").is_some());
        })
        .unwrap();
        click_menu_item("c1.cnt.q", cx);

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["u_solo.reg_s.q", "c1.cnt.q"]
            );
            let panel = shell.read(cx).hardware_debuggers[0].clone();
            assert_eq!(
                panel.read(cx).config.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["u_solo.reg_s.q", "c1.cnt.q"]
            );
        })
        .unwrap();

        // 5. Clicking "Select All (2)" adds the remaining instance without duplicating `c1.cnt.q`.
        right_click_at(child_file, "dff cnt[8]", 5, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let submenu_trigger = window.find_by_label("Add to Debugger");
            window.pointer_move(submenu_trigger.bounds().center(), None, cx);
            window.render_frame(cx);
        })
        .unwrap();
        click_menu_item("Select All (2)", cx);

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["u_solo.reg_s.q", "c1.cnt.q", "c2.cnt.q"]
            );
            let panel = shell.read(cx).hardware_debuggers[0].clone();
            assert_eq!(
                panel.read(cx).config.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["u_solo.reg_s.q", "c1.cnt.q", "c2.cnt.q"]
            );
        })
        .unwrap();

        // 6. Clicking "Select All (2)" when all are already probed removes both instances
        //    while preserving unrelated probes (`u_solo.reg_s.q`).
        right_click_at(child_file, "dff cnt[8]", 5, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let submenu_trigger = window.find_by_label("Add to Debugger");
            window.pointer_move(submenu_trigger.bounds().center(), None, cx);
            window.render_frame(cx);
        })
        .unwrap();
        click_menu_item("Select All (2)", cx);

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["u_solo.reg_s.q"]
            );
        })
        .unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = (top_file, child_file, solo_file);
    }
}

#[gpui_kit::test]
fn hardware_debugger_warns_immediately_for_unknown_clock_timing(cx: &mut TestAppContext) {
    use alchitry_build::{ClockTiming, TimingSummary};
    use alchitry_project::{DebugProbeDomain, NewFileKind, create_project_file};

    use crate::workspace::BuildState;

    let (_directory, project_path) = project();
    let top_path = project_path
        .parent()
        .unwrap()
        .join("source")
        .join("alchitry_top.luc");
    let top_src = std::fs::read_to_string(&top_path).unwrap();
    std::fs::write(
        &top_path,
        top_src.replace(
            "input clk,              // 100MHz clock",
            "input clk,              // 100MHz clock\n    input ext_clk,",
        ),
    )
    .unwrap();
    let custom_acf_path = create_project_file(
        &project_path,
        "constraint/custom_clk.acf",
        NewFileKind::Acf,
        "",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);

        // Open Hardware Debugger (starts in Probe Setup with default `clk`, which is constrained
        // to 100 MHz in `alchitry.acf`).
        fast_click(window, "hardware-debugger", cx);
        assert!(window.try_find("dbg-clock-picker").is_some());
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_none());

        // Opening the clock picker shows known frequency for `clk` and unknown-timing warning
        // indicators for unconstrained 1-bit signals (e.g. `ext_clk` at option index 1).
        fast_click(window, "dbg-clock-picker", cx);
        assert!(window.try_find("dbg-clock-popover").is_some());
        assert!(window.try_find(("dbg-clock-option-freq", 0usize)).is_some());
        assert!(
            window
                .try_find(("dbg-clock-option-unknown", 0usize))
                .is_none()
        );
        assert!(
            window
                .try_find(("dbg-clock-option-unknown", 1usize))
                .is_some()
        );
        assert!(window.try_find(("dbg-clock-option-freq", 1usize)).is_none());

        // Selecting an unconstrained signal immediately shows the Probe Setup warning banner,
        // even before enabling Include in Build or building.
        fast_click(window, ("dbg-clock-option", 1usize), cx);
        assert!(window.try_find("dbg-clock-popover").is_none());
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_some());

        // Switching back to the ACF-constrained `clk` clears the warning immediately.
        fast_click(window, "dbg-clock-picker", cx);
        fast_click(window, ("dbg-clock-option", 0usize), cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_none());

        // A PLL/generated clock shows the warning when no build timing report knows its period,
        // and clears immediately once build timing provides it.
        let panel = shell.read(cx).hardware_debuggers[0].clone();
        panel.update(cx, |panel, cx| {
            panel.config.domains = vec![DebugProbeDomain {
                clock: "u_pll.clk_25m".to_owned(),
                reset: None,
                clock_freq_hz: None,
                signals: Vec::new(),
            }];
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_some());

        shell.update(cx, |shell, cx| {
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                timing: Some(TimingSummary {
                    clocks: vec![
                        ClockTiming {
                            name: "clk".to_owned(),
                            period_ns: Some(10.0),
                            ..Default::default()
                        },
                        ClockTiming {
                            name: "u_pll/clk_25m".to_owned(),
                            period_ns: Some(40.0),
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }),
                utilization: None,
            });
            shell.notify_panels(cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_none());

        // A submodule signal sharing the `clk` leaf name (`reset_cond.clk`) must still warn
        // rather than falsely matching top-level `clk` in the build timing summary.
        panel.update(cx, |panel, cx| {
            panel.config.domains[0].clock = "reset_cond.clk".to_owned();
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_some());

        // Selecting an unconstrained ACF pin (`rst_n`) warns immediately even when a previous
        // build timing report exists.
        panel.update(cx, |panel, cx| {
            panel.config.domains[0].clock = "rst_n".to_owned();
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_some());

        // Selecting an unconstrained port (`ext_clk`) warns immediately, adding a FREQUENCY(...)
        // constraint in a writable ACF file clears the warning on live document update, and
        // removing FREQUENCY(...) brings the warning back immediately.
        panel.update(cx, |panel, cx| {
            panel.config.domains[0].clock = "ext_clk".to_owned();
            cx.notify();
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_some());

        let acf_id = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .iter()
            .find(|doc| doc.path == custom_acf_path)
            .expect("custom_clk.acf loaded")
            .id;
        shell.update(cx, |shell, cx| {
            assert!(shell.shared.documents.borrow_mut().update_text(
                acf_id,
                "STANDARD(LVCMOS33) {\n    pin ext_clk A2 FREQUENCY(50MHz)\n}\n".to_owned(),
            ));
            shell.notify_panels(cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_none());

        shell.update(cx, |shell, cx| {
            assert!(shell.shared.documents.borrow_mut().update_text(
                acf_id,
                "STANDARD(LVCMOS33) {\n    pin ext_clk A2\n}\n".to_owned(),
            ));
            shell.notify_panels(cx);
        });
        window.render_frame(cx);
        assert!(window.try_find("dbg-setup-clock-freq-warning").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn hardware_debugger_systemverilog_signal_tree_clock_picker_and_editor_context_menu(
    cx: &mut TestAppContext,
) {
    use std::fs;

    use crate::ui_tests::support::TestDirectory;

    const SUB_SV: &str = "\
module sub_sv #(
    parameter int W = 8
) (
    input  logic         clk,
    output logic [W-1:0] y
);
    logic [W-1:0] inner_cnt;
    always_ff @(posedge clk) begin
        inner_cnt <= inner_cnt + 1'b1;
    end
    assign y = inner_cnt;
endmodule
";
    const TOP_SV: &str = "\
module alchitry_top (
    input  logic       clk,
    output logic [7:0] led
);
    logic [7:0] bus_a;
    logic [7:0] bus_b;
    sub_sv #(.W(8)) u_a (.clk(clk), .y(bus_a));
    sub_sv #(.W(8)) u_b (.clk(clk), .y(bus_b));
    assign led = bus_a ^ bus_b;
endmodule
";

    let directory = TestDirectory::new();
    let source_dir = directory.0.join("source");
    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("alchitry_top.sv"), TOP_SV).unwrap();
    fs::write(source_dir.join("sub_sv.sv"), SUB_SV).unwrap();
    let alp_path = directory.0.join("SvDbgProj.alp");
    fs::write(
        &alp_path,
        serde_json::json!({
            "project": {
                "type": "V1.3",
                "board": "Alchitry Au",
                "projectName": "SvDbgProj",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.sv" }, "top": true },
                    { "file": { "type": "DiskFile", "path": "source/sub_sv.sv" }, "top": false }
                ],
                "constraintFiles": []
            }
        })
        .to_string(),
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (top_file, sub_file) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, alp_path.clone(), window, cx);
            });
            window.render_frame(cx);
            let docs = shell.read(cx).shared.documents.borrow();
            let top = docs
                .iter()
                .find(|d| d.path.ends_with("alchitry_top.sv"))
                .unwrap()
                .id;
            let sub = docs
                .iter()
                .find(|d| d.path.ends_with("sub_sv.sv"))
                .unwrap()
                .id;
            (top, sub)
        })
        .unwrap();

    // Open Hardware Debugger panel and verify SV signals & SV 1-bit clock appear in Probe Setup.
    cx.update_window(window_handle.into(), |_, window, cx| {
        fast_click(window, "hardware-debugger", cx);
        assert!(window.try_find("hardware-debugger-panel").is_some());
        assert!(window.try_find(("dbg-tree-node", 0usize)).is_some());
        assert!(window.try_find(("dbg-signal-row", 0usize)).is_some());

        // Clock picker exposes 1-bit SV `clk`.
        fast_click(window, "dbg-clock-picker", cx);
        assert!(window.try_find("dbg-clock-popover").is_some());
        assert!(window.try_find(("dbg-clock-option", 0usize)).is_some());
        fast_click(window, ("dbg-clock-option", 0usize), cx);
        assert!(window.try_find("dbg-clock-popover").is_none());
    })
    .unwrap();

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        use gpui_kit::{MouseButton, test::TestEventExt};

        let right_click_at = |file: alchitry_diagnostics::FileId,
                              needle: &str,
                              within: usize,
                              cx: &mut TestAppContext| {
            let point = cx
                .update_window(window_handle.into(), |_, window, cx| {
                    shell.update(cx, |shell, cx| {
                        shell.open_file(file, window, cx);
                    });
                    window.render_frame(cx);
                    let editor = shell
                        .read(cx)
                        .editor_panels
                        .iter()
                        .find(|entry| entry.panel.read(cx).file == file)
                        .unwrap()
                        .panel
                        .read(cx)
                        .editor
                        .clone();
                    let text = editor.read(cx).value().to_string();
                    let offset = text.find(needle).expect("needle in editor") + within;
                    let range = offset..(offset + 1);
                    editor
                        .read(cx)
                        .range_to_bounds(&range)
                        .expect("signal bounds visible")
                        .center()
                })
                .unwrap();

            cx.update_window(window_handle.into(), |_, window, cx| {
                window.pointer_move(point, None, cx);
                window.pointer_down(point, MouseButton::Right, cx);
                window.pointer_up(point, MouseButton::Right, cx);
            })
            .unwrap();
            cx.run_until_parked();
        };

        // 1. Right-click SV signal `bus_a` in `alchitry_top.sv` -> "Add to Debugger".
        right_click_at(top_file, "assign led = bus_a", 14, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let add_item = window.find_by_label("Add to Debugger");
            fast_click(window, add_item.path().last().unwrap().clone(), cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["bus_a"]
            );
        })
        .unwrap();

        // 2. Right-click multi-instance SV signal `inner_cnt` in `sub_sv.sv` -> submenu with both instances.
        right_click_at(sub_file, "assign y = inner_cnt", 12, cx);
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let submenu_trigger = window.find_by_label("Add to Debugger");
            window.pointer_move(submenu_trigger.bounds().center(), None, cx);
            window.render_frame(cx);
            assert!(window.try_find_by_label("Select All (2)").is_some());
            assert!(window.try_find_by_label("u_a.inner_cnt").is_some());
            assert!(window.try_find_by_label("u_b.inner_cnt").is_some());
            let center = window.find_by_label("Select All (2)").bounds().center();
            window.pointer_move(center, None, cx);
            window.pointer_down(center, MouseButton::Left, cx);
            window.pointer_up(center, MouseButton::Left, cx);
        })
        .unwrap();
        cx.run_until_parked();

        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let cfg = DebugConfig::load_sidecar(&alp_path).expect("debug.json saved");
            assert_eq!(
                cfg.domains[0]
                    .signals
                    .iter()
                    .map(|s| s.path.as_str())
                    .collect::<Vec<_>>(),
                vec!["bus_a", "u_a.inner_cnt", "u_b.inner_cnt"]
            );
        })
        .unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        let _ = (top_file, sub_file);
    }
}

#[gpui_kit::test]
fn hardware_debugger_streaming_bandwidth_meter_drop_indicator_and_follow(cx: &mut TestAppContext) {
    use std::sync::Arc;

    use alchitry_waveform::StreamingWaveformBuilder;

    use crate::panels::debugger::worker::{StreamTelemetry, StreamingFrame};

    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);

        fast_click(window, "hardware-debugger", cx);
        fast_click(window, "dbg-tab-capture", cx);

        let panel = shell.read(cx).hardware_debuggers[0].clone();

        // Attach a 100 MHz Balanced core with 1-bit `a` and 8-bit `bus`, and enable streaming + Follow.
        let specs = panel.update(cx, |panel, cx| {
            let sigs = manifest_signals_from_specs(&[("a", 1), ("bus", 8)]);
            let caps = CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_PRETRIGGER | CAP_STREAMING;
            let manifest = DebugManifest {
                schema_hash: 0xABCD_1234,
                board: "Au".into(),
                flex_buffer: FlexibleBufferMode::PowerOfTwo,
                rle_mode: DebugRleMode::Word,
                transport: alchitry_project::DebugTransportChoice::Jtag,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                ram_width: 24,
                ram_depth: 1024,
                page_words: 0,
                capabilities: caps,
                jtag_chain: 4,
                clock_signal: "clk".into(),
                clock_freq_hz: Some(100_000_000),
                signals: sigs,
            };
            let info = CoreInfo {
                protocol_version: PROTOCOL_VERSION,
                schema_hash: 0xABCD_1234,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                ram_width: 24,
                ram_depth: 1024,
                page_words: 0,
                capabilities: caps,
            };
            panel.state.attach(info, Some(manifest));
            panel.state.streaming_mode = true;
            panel.live_follow = true;
            let specs = panel.state.build_hardware_signal_specs();
            cx.notify();
            specs
        });

        let period_ps = 10_000u64;
        let mut builder = StreamingWaveformBuilder::new(specs, period_ps, 4_096);
        for c in 0..200u64 {
            let word = ((c & 1) as u32) | (((c & 0xFF) as u32) << 1);
            builder.push_sample(c, &[word]);
        }

        let make_status = |state: CaptureState, overflow: bool, dropped: u32, samples: u64| {
            CoreStatus::streaming_snapshot(state, overflow, samples, dropped)
        };

        // Frame 1: clean live stream at 42% bandwidth, 0 drops.
        let frame1 = StreamingFrame {
            status: make_status(CaptureState::Streaming, false, 0, 200),
            waveform: Arc::new(builder.snapshot(&[], None, Vec::new())),
            cycle_mode: false,
            captured_samples: 200,
            dropped_cycles: 0,
            telemetry: Some(StreamTelemetry {
                bytes_per_sec: 750_000.0,
                max_bytes_per_sec: 1_785_000.0,
                utilization: 0.42,
                peak_utilization: 0.42,
                slot_fill: 0.45,
                total_words: 200,
                overflow_seen: false,
                dropping_now: false,
                dropped_cycles: 0,
                seq_gaps: 0,
                streaming: true,
            }),
            streaming_update: true,
        };
        panel.update(cx, |panel, cx| panel.apply_streaming_frame(frame1, cx));
        window.render_frame(cx);

        assert_eq!(
            window.find("dbg-bandwidth-meter").label(),
            Some("BW 42% · 750 KB/s")
        );
        assert_eq!(window.find("dbg-drop-indicator").label(), Some("0 drops"));
        assert!(window.try_find("dbg-wave-follow").is_some());

        // Zoom in to a 50-cycle (500,000 ps) oscilloscope window.
        panel.update(cx, |panel, cx| {
            let mut vp = panel.waveform_viewport.borrow_mut();
            vp.view_start_ps = 1_500_000.0;
            vp.view_end_ps = 2_000_000.0;
            cx.notify();
        });
        window.render_frame(cx);

        // Frame 2: stream grows to 400 cycles (4,000,000 ps) and reports active drops.
        for c in 200..400u64 {
            let word = ((c & 1) as u32) | (((c & 0xFF) as u32) << 1);
            builder.push_sample(c, &[word]);
        }
        let frame2 = StreamingFrame {
            status: make_status(CaptureState::Streaming, true, 42, 400),
            waveform: Arc::new(builder.snapshot(&[], None, Vec::new())),
            cycle_mode: false,
            captured_samples: 400,
            dropped_cycles: 42,
            telemetry: Some(StreamTelemetry {
                bytes_per_sec: 1_750_000.0,
                max_bytes_per_sec: 1_785_000.0,
                utilization: 0.98,
                peak_utilization: 0.98,
                slot_fill: 1.0,
                total_words: 400,
                overflow_seen: true,
                dropping_now: true,
                dropped_cycles: 42,
                seq_gaps: 0,
                streaming: true,
            }),
            streaming_update: true,
        };
        panel.update(cx, |panel, cx| panel.apply_streaming_frame(frame2, cx));
        window.render_frame(cx);

        // Oscilloscope Follow must roll the zoomed window to track the live leading edge
        // while keeping the user's ~500,000 ps zoom span intact.
        {
            let vp = panel.read(cx).waveform_viewport.borrow();
            let span = vp.view_end_ps - vp.view_start_ps;
            assert!(
                vp.view_end_ps >= 4_000_000.0,
                "live follow must roll viewport to live edge (got view_end_ps={})",
                vp.view_end_ps
            );
            assert!(
                (span - 500_000.0).abs() < 1.0,
                "live follow must preserve user zoom span (got {span})"
            );
        }
        assert_eq!(
            window.find("dbg-bandwidth-meter").label(),
            Some("BW 98% · 1.75 MB/s")
        );
        assert_eq!(
            window.find("dbg-drop-indicator").label(),
            Some("DROPPING · 42 cyc")
        );

        // Toggle Follow OFF via the toolbar button -> incoming frames must keep user's window pinned.
        fast_click(window, "dbg-wave-follow", cx);
        assert!(!panel.read(cx).live_follow);
        let (paused_start, paused_end) = {
            let vp = panel.read(cx).waveform_viewport.borrow();
            (vp.view_start_ps, vp.view_end_ps)
        };

        // Frame 3: stream grows to 600 cycles (6,000,000 ps) and stops with latched 42 drops.
        for c in 400..600u64 {
            let word = ((c & 1) as u32) | (((c & 0xFF) as u32) << 1);
            builder.push_sample(c, &[word]);
        }
        let frame3 = StreamingFrame {
            status: make_status(CaptureState::Done, true, 42, 600),
            waveform: Arc::new(builder.snapshot(&[], None, Vec::new())),
            cycle_mode: false,
            captured_samples: 600,
            dropped_cycles: 42,
            telemetry: Some(StreamTelemetry {
                bytes_per_sec: 0.0,
                max_bytes_per_sec: 1_785_000.0,
                utilization: 0.0,
                peak_utilization: 0.98,
                slot_fill: 0.0,
                total_words: 600,
                overflow_seen: true,
                dropping_now: false,
                dropped_cycles: 42,
                seq_gaps: 0,
                streaming: false,
            }),
            streaming_update: true,
        };
        panel.update(cx, |panel, cx| panel.apply_streaming_frame(frame3, cx));
        window.render_frame(cx);

        {
            let vp = panel.read(cx).waveform_viewport.borrow();
            assert!((vp.view_start_ps - paused_start).abs() < 1e-6);
            assert!((vp.view_end_ps - paused_end).abs() < 1e-6);
        }
        assert_eq!(
            window.find("dbg-drop-indicator").label(),
            Some("Dropped 42 cyc")
        );

        // Toggle Follow back ON -> snaps viewport immediately to live edge (6,000,000 ps).
        fast_click(window, "dbg-wave-follow", cx);
        assert!(panel.read(cx).live_follow);
        {
            let vp = panel.read(cx).waveform_viewport.borrow();
            assert!(
                vp.view_end_ps >= 6_000_000.0,
                "re-enabling Follow must snap viewport to live edge (got {})",
                vp.view_end_ps
            );
            assert!(((vp.view_end_ps - vp.view_start_ps) - 500_000.0).abs() < 1.0);
        }

        // Expand the 8-bit `bus` row on the streaming frame and verify zero-copy bit rows & bit edge jump.
        let bit0_id = 1u64 << 16;
        fast_click(window, ("dbg-row-expand", 1usize), cx);
        assert!(window.try_find(("dbg-bit-row", bit0_id)).is_some());
        fast_click(window, ("dbg-bit-row", bit0_id), cx);
        panel.update(cx, |panel, cx| {
            panel.waveform_viewport.borrow_mut().cursor_ps = Some(0);
            cx.notify();
        });
        window.render_frame(cx);
        fast_click(window, "dbg-wave-next-edge", cx);
        assert_eq!(
            panel.read(cx).waveform_viewport.borrow().cursor_ps,
            Some(period_ps)
        );

        // Starting a fresh capture session must clear stale drop/overflow state immediately.
        panel.update(cx, |panel, cx| {
            panel.reset_capture_session_state();
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("dbg-bandwidth-meter").label(),
            Some("BW 0% · 0 B/s")
        );
        assert_eq!(window.find("dbg-drop-indicator").label(), Some("0 drops"));
    })
    .unwrap();
}

#[gpui_kit::test]
fn hardware_debugger_stream_slot_coalescing_pan_error_preservation_and_link_errors(
    cx: &mut TestAppContext,
) {
    use std::sync::Arc;

    use alchitry_waveform::StreamingWaveformBuilder;
    use gpui_kit::{MouseButton, point, px, test::TestEventExt};

    use crate::panels::debugger::{
        HardwareDebuggerPanel,
        worker::{DebuggerEvent, StreamTelemetry, StreamingFrame, StreamingFrameSlot},
    };

    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);

        fast_click(window, "hardware-debugger", cx);
        fast_click(window, "dbg-tab-capture", cx);

        let panel = shell.read(cx).hardware_debuggers[0].clone();
        let specs = panel.update(cx, |panel, cx| {
            let sigs = manifest_signals_from_specs(&[("a", 1), ("bus", 8)]);
            let caps = CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_PRETRIGGER | CAP_STREAMING;
            let manifest = DebugManifest {
                schema_hash: 0x1122_3344,
                board: "Au".into(),
                flex_buffer: FlexibleBufferMode::PowerOfTwo,
                rle_mode: DebugRleMode::Word,
                transport: alchitry_project::DebugTransportChoice::Jtag,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                ram_width: 24,
                ram_depth: 1024,
                page_words: 0,
                capabilities: caps,
                jtag_chain: 4,
                clock_signal: "clk".into(),
                clock_freq_hz: Some(100_000_000),
                signals: sigs,
            };
            let info = CoreInfo {
                protocol_version: PROTOCOL_VERSION,
                schema_hash: 0x1122_3344,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                ram_width: 24,
                ram_depth: 1024,
                page_words: 0,
                capabilities: caps,
            };
            panel.state.attach(info, Some(manifest));
            panel.state.streaming_mode = true;
            panel.live_follow = true;
            let specs = panel.state.build_hardware_signal_specs();
            cx.notify();
            specs
        });

        let period_ps = 10_000u64;
        let mut builder = StreamingWaveformBuilder::new(specs, period_ps, 4_096);
        for c in 0..100u64 {
            builder.push_sample(c, &[(c & 1) as u32 | (((c & 0xFF) as u32) << 1)]);
        }

        // 1. Exercise the real `StreamFrameReady` -> `StreamingFrameSlot::take()` coalescing batch path.
        let slot = StreamingFrameSlot::default();
        let initial_frame = StreamingFrame {
            status: CoreStatus::streaming_snapshot(CaptureState::Streaming, false, 100, 0),
            waveform: Arc::new(builder.snapshot(&[], None, Vec::new())),
            cycle_mode: false,
            captured_samples: 100,
            dropped_cycles: 0,
            telemetry: Some(StreamTelemetry {
                bytes_per_sec: 400_000.0,
                max_bytes_per_sec: 1_750_000.0,
                utilization: 0.23,
                peak_utilization: 0.23,
                slot_fill: 0.25,
                total_words: 100,
                overflow_seen: false,
                dropping_now: false,
                dropped_cycles: 0,
                seq_gaps: 0,
                streaming: true,
            }),
            streaming_update: false,
        };
        assert!(slot.publish(initial_frame));
        assert!(slot.is_pending());

        let mut batch = vec![DebuggerEvent::StreamFrameReady];
        HardwareDebuggerPanel::coalesce_worker_event(&mut batch, DebuggerEvent::StreamFrameReady);
        assert_eq!(
            batch.len(),
            1,
            "consecutive StreamFrameReady events must coalesce"
        );

        panel.update(cx, |panel, cx| {
            assert!(panel.apply_worker_event_batch(batch, &slot, window, cx));
        });
        assert!(!slot.is_pending(), "batch drain must consume slot");
        assert_eq!(
            panel.read(cx).live_status.as_ref().map(|s| s.sample_count),
            Some(100)
        );
        window.render_frame(cx);

        // 2. B18: A command error arriving mid-stream must NOT be cleared by continuation frames.
        for c in 100..150u64 {
            builder.push_sample(c, &[(c & 1) as u32 | (((c & 0xFF) as u32) << 1)]);
        }
        let cont_frame = StreamingFrame {
            status: CoreStatus::streaming_snapshot(CaptureState::Streaming, false, 150, 0),
            waveform: Arc::new(builder.snapshot(&[], None, Vec::new())),
            cycle_mode: false,
            captured_samples: 150,
            dropped_cycles: 0,
            telemetry: Some(StreamTelemetry {
                bytes_per_sec: 420_000.0,
                max_bytes_per_sec: 1_750_000.0,
                utilization: 0.24,
                peak_utilization: 0.24,
                slot_fill: 0.25,
                total_words: 150,
                overflow_seen: false,
                dropping_now: false,
                dropped_cycles: 0,
                seq_gaps: 0,
                streaming: true,
            }),
            streaming_update: true,
        };
        assert!(slot.publish(cont_frame));
        let mut err_and_frame = vec![DebuggerEvent::Error("ForceTrigger failed".to_owned())];
        HardwareDebuggerPanel::coalesce_worker_event(
            &mut err_and_frame,
            DebuggerEvent::StreamFrameReady,
        );
        panel.update(cx, |panel, cx| {
            panel.apply_worker_event_batch(err_and_frame, &slot, window, cx);
        });
        assert_eq!(
            panel.read(cx).last_error.as_deref(),
            Some("ForceTrigger failed"),
            "continuation streaming frames must preserve command errors"
        );
        assert_eq!(
            panel.read(cx).live_status.as_ref().map(|s| s.sample_count),
            Some(150)
        );

        // 3. B17: Intra-burst sequence gaps render as "Link err · N", NOT "Dropped".
        let link_err_batch = vec![DebuggerEvent::Telemetry(StreamTelemetry {
            bytes_per_sec: 420_000.0,
            max_bytes_per_sec: 1_750_000.0,
            utilization: 0.24,
            peak_utilization: 0.24,
            slot_fill: 0.25,
            total_words: 150,
            overflow_seen: false,
            dropping_now: false,
            dropped_cycles: 0,
            seq_gaps: 3,
            streaming: true,
        })];
        panel.update(cx, |panel, cx| {
            panel.apply_worker_event_batch(link_err_batch, &slot, window, cx);
        });
        window.render_frame(cx);
        assert_eq!(
            window.find("dbg-drop-indicator").label(),
            Some("Link err · 3")
        );

        // 4. Drag-panning the debugger waveform canvas disables live Follow mode.
        assert!(panel.read(cx).live_follow);
        let canvas_bounds = window.find("dbg-capture-waveform-pane").bounds();
        let drag_start = canvas_bounds.center();
        let drag_end = point(drag_start.x + px(48.0), drag_start.y);
        window.pointer_move(drag_start, None, cx);
        window.pointer_down(drag_start, MouseButton::Left, cx);
        window.pointer_move(drag_end, Some(MouseButton::Left), cx);
        window.pointer_up(drag_end, MouseButton::Left, cx);
        window.render_frame(cx);
        assert!(
            !panel.read(cx).live_follow,
            "dragging the debugger waveform canvas must disable live_follow"
        );

        // 5. Starting a fresh capture (`streaming_update: false`) clears `last_error`.
        let fresh_capture = StreamingFrame {
            status: CoreStatus::streaming_snapshot(CaptureState::Done, false, 150, 0),
            waveform: Arc::new(builder.snapshot(&[], None, Vec::new())),
            cycle_mode: false,
            captured_samples: 150,
            dropped_cycles: 0,
            telemetry: None,
            streaming_update: false,
        };
        panel.update(cx, |panel, cx| {
            panel.apply_worker_event_batch(
                vec![DebuggerEvent::CaptureReady(fresh_capture)],
                &slot,
                window,
                cx,
            );
        });
        assert!(
            panel.read(cx).last_error.is_none(),
            "fresh non-continuation CaptureReady must clear previous command errors"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn debugger_waveform_canvas_drag_scrolls_both_axes_with_momentum(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;

    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    let (panel, canvas_center) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            fast_click(window, "hardware-debugger", cx);
            fast_click(window, "dbg-tab-capture", cx);

            let panel = shell.read(cx).hardware_debuggers[0].clone();
            panel.update(cx, |panel, cx| {
                let specs: Vec<(String, u32)> = (0..36usize)
                    .map(|i| (format!("probe_{i:02}"), 1u32))
                    .collect();
                let sigs = manifest_signals_from_specs(
                    &specs
                        .iter()
                        .map(|(n, w)| (n.as_str(), *w))
                        .collect::<Vec<_>>(),
                );
                let caps = CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_PRETRIGGER;
                let manifest = DebugManifest {
                    schema_hash: 0xABCD_1234,
                    board: "Au".into(),
                    flex_buffer: FlexibleBufferMode::PowerOfTwo,
                    rle_mode: DebugRleMode::Word,
                    transport: alchitry_project::DebugTransportChoice::Jtag,
                    probe_width: 36,
                    capture_width: 36,
                    trigger_width: 36,
                    ram_width: 48,
                    ram_depth: 1024,
                    page_words: 0,
                    capabilities: caps,
                    jtag_chain: 4,
                    clock_signal: "clk".into(),
                    clock_freq_hz: Some(100_000_000),
                    signals: sigs,
                };
                let info = CoreInfo {
                    protocol_version: PROTOCOL_VERSION,
                    schema_hash: 0xABCD_1234,
                    probe_width: 36,
                    capture_width: 36,
                    trigger_width: 36,
                    ram_width: 48,
                    ram_depth: 1024,
                    page_words: 0,
                    capabilities: caps,
                };
                panel.state.attach(info, Some(manifest));
                let samples = (0..100u64)
                    .map(|cycle| DecodedSample {
                        cycle,
                        words: vec![(cycle & 1) as u32, 0],
                    })
                    .collect();
                let capture = DecodedCapture {
                    probe_width: 36,
                    samples,
                    trigger_index: Some(50),
                    wrapped: false,
                    total_samples: 100,
                    dropped_cycles: 0,
                    overflow_gaps: Vec::new(),
                };
                panel.state.apply_decoded_capture(&capture);
                panel.sync_viewport_for_capture(false, false);
                // Zoom in around middle so horizontal pan has ample room in both directions.
                panel.waveform_viewport.borrow_mut().zoom_around(0.5, 0.2);
                cx.notify();
            });
            window.render_frame(cx);
            // Second render ensures measured capture_list_height is reflected in capture_max_scroll_y.
            window.render_frame(cx);
            let bounds = window.find("dbg-capture-waveform-pane").bounds();
            (panel, bounds.center())
        })
        .unwrap();

    let read_state = |cx: &mut TestAppContext| -> (f64, f32) {
        cx.update_window(window_handle.into(), |_, _, cx| {
            let vp_start = panel.read(cx).waveform_viewport.borrow().view_start_ps;
            let scroll_y = panel.read(cx).capture_scroll_y();
            (vp_start, scroll_y)
        })
        .unwrap()
    };

    let (initial_start, initial_scroll) = read_state(cx);
    assert_eq!(initial_scroll, 0.0);

    // Diagonal fling (drag left & up): pans forward in time and scrolls probes downward.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(canvas_center, None, cx);
        window.pointer_down(canvas_center, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    for step in 1..=3 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        let pos = gpui_kit::point(
            canvas_center.x - gpui_kit::px(step as f32 * 22.0),
            canvas_center.y - gpui_kit::px(step as f32 * 18.0),
        );
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(pos, Some(gpui_kit::MouseButton::Left), cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    cx.update_window(window_handle.into(), |_, window, cx| {
        let end = gpui_kit::point(
            canvas_center.x - gpui_kit::px(66.0),
            canvas_center.y - gpui_kit::px(54.0),
        );
        window.pointer_up(end, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();

    let (after_drag_start, after_drag_scroll) = read_state(cx);
    assert!(
        after_drag_start > initial_start,
        "expected horizontal drag to pan forward (initial={initial_start}, after={after_drag_start})"
    );
    assert!(
        after_drag_scroll > 15.0,
        "expected vertical drag to scroll debugger rows down (got {after_drag_scroll})"
    );

    for _ in 0..40 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    let (final_start, final_scroll) = read_state(cx);
    assert!(
        final_start > after_drag_start + 100.0,
        "expected horizontal momentum coasting on debugger waveform (drag={after_drag_start}, final={final_start})"
    );
    assert!(
        final_scroll > after_drag_scroll + 25.0,
        "expected vertical momentum coasting on debugger waveform (drag={after_drag_scroll}, final={final_scroll})"
    );
}
