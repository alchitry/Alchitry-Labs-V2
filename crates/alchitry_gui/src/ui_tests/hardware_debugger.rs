use alchitry_interface::debugger::{
    CAP_COMPACTOR, CAP_POW2_PACK, CAP_PRETRIGGER, CoreInfo, DebugProfile, DecodedCapture,
    DecodedSample,
};
use alchitry_project::{DebugConfig, DebugManifest, DebugProfileChoice, ResolvedDebugProfile};
use gpui_kit::{
    AppContext, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::debugger::state::manifest_signals_from_specs,
    services::{
        board_connections::BoardConnections,
        settings::{SavedPane, SavedTab},
    },
    ui_tests::support::{open_project_for_ui_test, project, workspace},
};

#[gpui_kit::test]
fn hardware_debugger_opens_from_toolbar_edits_debug_json_and_opens_captured_waveform(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    let layout = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
            });
            window.render_frame(cx);
            assert!(shell.read(cx).hardware_debuggers.is_empty());

            // Clicking the toolbar button opens the singleton Hardware Debugger tab.
            window.click("hardware-debugger", cx);
            window.render_frame(cx);
            assert_eq!(shell.read(cx).hardware_debuggers.len(), 1);
            assert!(window.try_find("hardware-debugger-panel").is_some());

            // Clicking again focuses the existing singleton instead of opening duplicates.
            window.click("hardware-debugger", cx);
            window.render_frame(cx);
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
            // The hierarchical project signal tree starts with the top-level module expanded
            // (and child modules collapsed), so root signal checkboxes are immediately visible.
            window.click("dbg-prof-balanced", cx);
            window.render_frame(cx);
            assert!(window.try_find(("dbg-tree-node", 0usize)).is_some());
            assert!(window.try_find(("dbg-signal-row", 0usize)).is_some());

            // Clicking the top-level module node collapses it and hides its signal rows;
            // clicking it again re-expands it so signal checkboxes can be toggled.
            window.click(("dbg-tree-node", 0usize), cx);
            window.render_frame(cx);
            assert!(window.try_find(("dbg-signal-row", 0usize)).is_none());

            window.click(("dbg-tree-node", 0usize), cx);
            window.render_frame(cx);
            assert!(window.try_find(("dbg-signal-row", 0usize)).is_some());

            window.click(("dbg-signal-check", 0usize), cx);
            window.render_frame(cx);
            let saved_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(saved_cfg.enabled);
            assert_eq!(saved_cfg.profile, DebugProfileChoice::Balanced);
            assert_eq!(saved_cfg.domains.len(), 1);
            assert_eq!(saved_cfg.domains[0].signals.len(), 1);

            // Unchecking removes the probe cleanly, and checking again re-adds it.
            window.click(("dbg-signal-check", 0usize), cx);
            window.render_frame(cx);
            let unchecked_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert!(unchecked_cfg.domains[0].signals.is_empty());

            window.click(("dbg-signal-check", 0usize), cx);
            window.render_frame(cx);
            let rechecked_cfg = DebugConfig::load_sidecar(&project_path).expect("debug.json saved");
            assert_eq!(rechecked_cfg.domains[0].signals.len(), 1);

            // Switch to Live Capture tab, verify board picker auto-populates with no Refresh item,
            // attach a simulated Balanced core, verify depth reclamation and waveform handoff into SimulationPanel.
            window.click("dbg-tab-live", cx);
            window.render_frame(cx);
            layout
        })
        .unwrap();

    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[alchitry_boards::Board::Au], cx);
    });
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("dbg-device-picker", cx);
        window.render_frame(cx);
        assert!(window.find_all_by_label("Alchitry Au · 1").len() >= 2);
        assert!(window.try_find_by_label("Refresh").is_none());
        window.click("dbg-device-picker", cx);
        window.render_frame(cx);

        let panel = shell.read(cx).hardware_debuggers[0].clone();
        let wave = panel.update(cx, |panel, cx| {
            let sigs = manifest_signals_from_specs(&[("a", 1), ("b", 1)]);
            let manifest = DebugManifest {
                schema_hash: 0x1234_5678,
                board: "Au".into(),
                profile: ResolvedDebugProfile::Balanced,
                transport: alchitry_project::DebugTransportChoice::Jtag,
                probe_width: 2,
                capture_width: 2,
                ram_width: 10,
                ram_depth: 1024,
                page_words: 0,
                jtag_chain: 4,
                clock_signal: "clk".into(),
                clock_freq_hz: 100_000_000,
                signals: sigs,
            };
            let info = CoreInfo {
                protocol_version: 1,
                schema_hash: 0x1234_5678,
                profile: DebugProfile::Balanced,
                probe_width: 2,
                capture_width: 2,
                ram_width: 10,
                ram_depth: 1024,
                page_words: 0,
                capabilities: CAP_COMPACTOR | CAP_POW2_PACK | CAP_PRETRIGGER,
            };
            panel.state.attach(info, Some(manifest));
            assert_eq!(panel.state.effective_uncompressed_depth(), 1024);

            // Disabling 1 of 2 bits doubles capture depth to 2048.
            panel.state.toggle_signal_enabled(1);
            assert_eq!(panel.state.effective_uncompressed_depth(), 2048);

            let capture = DecodedCapture {
                probe_width: 2,
                samples: vec![
                    DecodedSample {
                        cycle: 0,
                        words: vec![0b01],
                    },
                    DecodedSample {
                        cycle: 1,
                        words: vec![0b00],
                    },
                    DecodedSample {
                        cycle: 2,
                        words: vec![0b01],
                    },
                ],
                trigger_index: Some(1),
                wrapped: false,
                total_samples: 3,
                dropped_cycles: 0,
            };
            let w = panel.state.apply_decoded_capture(&capture);
            cx.notify();
            w
        });

        shell.update(cx, |shell, cx| {
            shell.open_hardware_capture_waveform(
                "Hardware Capture #1".to_owned(),
                wave,
                None,
                true,
                window,
                cx,
            );
        });
        window.render_frame(cx);
        assert_eq!(shell.read(cx).simulation_panels.len(), 1);
        assert!(
            shell
                .read(cx)
                .shared
                .simulation
                .borrow()
                .selected_waveform()
                .is_some()
        );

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
