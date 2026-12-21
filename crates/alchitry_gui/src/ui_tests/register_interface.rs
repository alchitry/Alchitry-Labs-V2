use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use alchitry_interface::{Result as InterfaceResult, SerialDevice};
use gpui_kit::{AppContext, TestAppContext, test::TestWindowExt};

use crate::{
    panels::register_interface::Radix,
    services::settings::{SavedPane, SavedTab},
};

use super::support::{workspace, workspace_with_width};

struct SharedMockState {
    registers: HashMap<u32, i32>,
    increment_on_read: Option<u32>,
}

struct MockRegisterSerial {
    state: Arc<Mutex<SharedMockState>>,
    rx_queue: Vec<u8>,
}

impl MockRegisterSerial {
    fn new(
        registers: impl IntoIterator<Item = (u32, i32)>,
        increment_on_read: Option<u32>,
    ) -> (Self, Arc<Mutex<SharedMockState>>) {
        let state = Arc::new(Mutex::new(SharedMockState {
            registers: registers.into_iter().collect(),
            increment_on_read,
        }));
        (
            Self {
                state: state.clone(),
                rx_queue: Vec::new(),
            },
            state,
        )
    }
}

impl SerialDevice for MockRegisterSerial {
    fn set_baudrate(&mut self, baud: u32) -> InterfaceResult<u32> {
        Ok(baud)
    }

    fn set_dtr_rts(&mut self, _: bool, _: bool) -> InterfaceResult<()> {
        Ok(())
    }

    fn set_timeouts(&mut self, _: u32, _: u32) -> InterfaceResult<()> {
        Ok(())
    }

    fn write_data(&mut self, data: &[u8]) -> InterfaceResult<usize> {
        let cmd = data[0];
        let is_write = (cmd & 0x80) != 0;
        let increment = (cmd & 0x40) != 0;
        let count = usize::from(cmd & 0x3F) + 1;
        let addr = u32::from_le_bytes([data[1], data[2], data[3], data[4]]);
        let mut guard = self.state.lock().unwrap();
        if is_write {
            let value = i32::from_le_bytes([data[5], data[6], data[7], data[8]]);
            guard.registers.insert(addr, value);
        } else {
            for offset in 0..count {
                let target = if increment {
                    addr.wrapping_add(offset as u32)
                } else {
                    addr
                };
                let increment_target = guard.increment_on_read;
                let val = {
                    let entry = guard.registers.entry(target).or_insert(0);
                    let current = *entry;
                    if increment_target == Some(target) {
                        *entry = entry.wrapping_add(1);
                    }
                    current
                };
                self.rx_queue.extend_from_slice(&val.to_le_bytes());
            }
        }
        Ok(data.len())
    }

    fn read_data_with_timeout(&mut self, data: &mut [u8]) -> InterfaceResult<usize> {
        let n = data.len().min(self.rx_queue.len());
        data[..n].copy_from_slice(&self.rx_queue[..n]);
        self.rx_queue.drain(..n);
        Ok(n)
    }

    fn read_data(&mut self, data: &mut [u8]) -> InterfaceResult<usize> {
        self.read_data_with_timeout(data)
    }

    fn flush_read_buffer(&mut self) -> InterfaceResult<()> {
        self.rx_queue.clear();
        Ok(())
    }
}

#[gpui_kit::test]
fn register_interface_opens_from_toolbar_and_persists_in_layout(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).register_interfaces.is_empty());

        // Launch via the toolbar button that previously held the TODO.
        window.click("register-interface", cx);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).register_interfaces.len(), 1);
        assert!(window.try_find("register-interface-panel").is_some());

        // Clicking the toolbar button again focuses the existing singleton tab.
        window.click("register-interface", cx);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).register_interfaces.len(), 1);

        // Layout capture includes SavedTab::RegisterInterface.
        let layout = shell
            .read(cx)
            .capture_editor_layout(cx)
            .expect("captured layout");
        let SavedPane::Tabs { tabs, .. } = &layout.center else {
            panic!("expected single tab group, got {:?}", layout.center);
        };
        assert!(tabs.contains(&SavedTab::RegisterInterface));

        // Closing the tab removes it from workspace state.
        let panel_id = shell.read(cx).register_interfaces[0].entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_register_interface(panel_id, window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).register_interfaces.is_empty());

        // Restoring the captured layout recreates the Register Interface tab.
        let restored = shell.update(cx, |shell, cx| {
            shell.restore_editor_layout(&layout, window, cx)
        });
        assert!(restored);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).register_interfaces.len(), 1);
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_interface_monitors_live_values_plots_graphs_and_shows_connection_indicator(
    cx: &mut TestAppContext,
) {
    let (window_handle, shell) = workspace(cx);
    let (mock_device, mock_state) = MockRegisterSerial::new([(0, 10), (1, 0)], Some(0));

    let panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("register-interface", cx);
            window.render_frame(cx);
            let panel = shell.read(cx).register_interfaces[0].clone();

            // Not connected yet and no detected boards => connect button is disabled and unpressed,
            // and pulsing link indicator is absent.
            let connect_btn = window.find("register-connect-toggle");
            assert_eq!(connect_btn.disabled(), Some(true));
            assert_eq!(connect_btn.checked(), Some(false));
            assert!(
                window
                    .try_find("register-interface-link-indicator")
                    .is_none()
            );

            // Connect to the mock FPGA register device.
            panel.update(cx, |panel, cx| {
                panel.connect_with_device(Box::new(mock_device), cx);
                panel.add_register(0, window, cx);
                panel.add_register(1, window, cx);
            });
            window.render_frame(cx);

            assert!(panel.read(cx).is_connected());
            assert_eq!(panel.read(cx).status(), "Connected");
            let connect_btn = window.find("register-connect-toggle");
            assert_ne!(connect_btn.disabled(), Some(true));
            assert_eq!(connect_btn.checked(), Some(true));
            assert!(
                window
                    .try_find("register-interface-link-indicator")
                    .is_some()
            );
            assert_eq!(panel.read(cx).rows.len(), 2);

            // Reordering moves address 1 before address 0 and back.
            panel.update(cx, |panel, cx| {
                panel.reorder_row(1, 0, cx);
            });
            assert_eq!(panel.read(cx).rows[0].address, 1);
            panel.update(cx, |panel, cx| {
                panel.reorder_row(0, 0, cx);
            });
            assert_eq!(panel.read(cx).rows[0].address, 0);

            // Write 0x2A (42) to address 1 and trigger a manual Read of address 0.
            panel.update(cx, |panel, cx| {
                panel.rows[1].value_state.set_radix(Radix::Hex);
                panel.rows[1].value_state.set_text("2A".to_owned());
                panel.trigger_write(1, cx);
                panel.trigger_read(0, cx);
                panel.step_test_device(cx);
            });
            window.render_frame(cx);

            assert_eq!(mock_state.lock().unwrap().registers.get(&1), Some(&42));
            assert!(!panel.read(cx).rows[0].running);
            assert!(!panel.read(cx).rows[1].running);
            assert_eq!(panel.read(cx).rows[0].value_state.value, 10);
            assert_eq!(panel.read(cx).rows[0].value_input.read(cx).value(), "10");

            // Enable Watch & Show Graph on address 0 to start live polling and plotting.
            panel.update(cx, |panel, cx| {
                panel.toggle_watch(0, cx);
                panel.toggle_graph(0, cx);
            });
            window.render_frame(cx);
            assert!(panel.read(cx).collecting_values);
            assert!(
                window
                    .try_find(("register-graph-container", 0usize))
                    .is_some()
            );

            // Step several live monitoring polls and verify the values stream into the graph.
            for _ in 0..4 {
                std::thread::sleep(Duration::from_millis(2));
                panel.update(cx, |panel, cx| panel.step_test_device(cx));
                window.render_frame(cx);
            }

            let samples = panel.read(cx).rows[0].graph_data.borrow().points().to_vec();
            assert_eq!(samples.len(), 4);
            // Each poll increments register 0, so values strictly increase (11, 12, 13, 14).
            assert_eq!(
                samples.iter().map(|s| s.raw_value).collect::<Vec<_>>(),
                vec![11, 12, 13, 14]
            );
            assert_eq!(panel.read(cx).rows[0].value_state.value, 14);
            assert_eq!(panel.read(cx).rows[0].value_input.read(cx).value(), "14");

            // Pause monitoring, reset graph history, and disconnect cleanly.
            panel.update(cx, |panel, cx| {
                panel.toggle_collecting(cx);
                panel.reset_all_data(cx);
                panel.disconnect(cx);
            });
            window.render_frame(cx);
            assert!(!panel.read(cx).collecting_values);
            assert!(!panel.read(cx).is_connected());
            assert!(panel.read(cx).rows[0].graph_data.borrow().is_empty());
            assert!(
                window
                    .try_find("register-interface-link-indicator")
                    .is_none()
            );
            panel
        })
        .unwrap();
    let _ = panel;
}

#[gpui_kit::test]
fn register_interface_animated_visibility_slides_horizontally_and_unmounts_when_hidden(
    cx: &mut TestAppContext,
) {
    let (window_handle, shell) = workspace(cx);
    let (panel, initial_config_width) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("register-interface", cx);
            window.render_frame(cx);
            let panel = shell.read(cx).register_interfaces[0].clone();
            panel.update(cx, |panel, cx| {
                panel.add_register(0, window, cx);
            });
            window.render_frame(cx);

            // Initially: labels & watch controls & graph are unmounted; config is visible at full width.
            assert!(
                window
                    .try_find(("register-row-label-visibility", 0usize))
                    .is_none()
            );
            assert!(
                window
                    .try_find("register-toolbar-watch-visibility")
                    .is_none()
            );
            assert!(
                window
                    .try_find(("register-row-graph-visibility", 0usize))
                    .is_none()
            );
            let config_width = window
                .find(("register-row-config-visibility", 0usize))
                .bounds()
                .size
                .width;
            assert!(
                config_width > gpui_kit::px(200.0),
                "expected full configuration width before hiding, got {config_width:?}"
            );

            // Hide configuration: stays mounted initially while beginning to slide out horizontally.
            window.click("register-toggle-config", cx);
            window.render_frame(cx);
            assert!(
                window
                    .try_find(("register-row-config-visibility", 0usize))
                    .is_some(),
                "configuration should stay mounted while animating out"
            );
            (panel, config_width)
        })
        .unwrap();

    // Mid-animation: width should have shrunk horizontally between 0 and initial_config_width.
    cx.executor().advance_clock(Duration::from_millis(90));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let mid_width = window
            .find(("register-row-config-visibility", 0usize))
            .bounds()
            .size
            .width;
        assert!(
            mid_width > gpui_kit::px(0.0) && mid_width < initial_config_width,
            "expected config width to animate smoothly between 0 and {initial_config_width:?}, got {mid_width:?}"
        );
    })
    .unwrap();

    // After spring settles: configuration unmounts cleanly.
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find(("register-row-config-visibility", 0usize))
                .is_none(),
            "configuration should unmount once exit animation settles"
        );

        // Show Labels, re-show Config, and enable Watch & Graph: all mount immediately
        // and slide open smoothly (not snapping from 0 to full).
        window.click("register-toggle-labels", cx);
        window.click("register-toggle-config", cx);
        panel.update(cx, |panel, cx| {
            panel.toggle_watch(0, cx);
            panel.toggle_graph(0, cx);
        });
        window.render_frame(cx);
        assert!(
            window
                .try_find(("register-row-label-visibility", 0usize))
                .is_some()
        );
        assert!(
            window
                .try_find(("register-row-config-visibility", 0usize))
                .is_some()
        );
        assert!(
            window
                .try_find("register-toolbar-watch-visibility")
                .is_some()
        );
        assert!(
            window
                .try_find(("register-row-graph-visibility", 0usize))
                .is_some()
        );
    })
    .unwrap();

    // Mid-expand animation: every expanding element must have intermediate non-zero
    // width/height rather than remaining at 0px until snapping full.
    cx.executor().advance_clock(Duration::from_millis(90));
    cx.run_until_parked();
    let (mid_label_width, mid_config_width, mid_watch_width, mid_graph_height) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            (
                window
                    .find(("register-row-label-visibility", 0usize))
                    .bounds()
                    .size
                    .width,
                window
                    .find(("register-row-config-visibility", 0usize))
                    .bounds()
                    .size
                    .width,
                window
                    .find("register-toolbar-watch-visibility")
                    .bounds()
                    .size
                    .width,
                window
                    .find(("register-row-graph-visibility", 0usize))
                    .bounds()
                    .size
                    .height,
            )
        })
        .unwrap();

    // After enter spring settles: labels, config, watch controls, and graph reach full size.
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let label_width = window
            .find(("register-row-label-visibility", 0usize))
            .bounds()
            .size
            .width;
        let config_width = window
            .find(("register-row-config-visibility", 0usize))
            .bounds()
            .size
            .width;
        let watch_width = window
            .find("register-toolbar-watch-visibility")
            .bounds()
            .size
            .width;
        let graph_height = window
            .find(("register-row-graph-visibility", 0usize))
            .bounds()
            .size
            .height;
        assert!(
            label_width > gpui_kit::px(140.0),
            "expected label field to expand to full width, got {label_width:?}"
        );
        assert!(
            mid_label_width > gpui_kit::px(5.0) && mid_label_width < label_width,
            "expected label field to animate smoothly during expand (0..{label_width:?}), got {mid_label_width:?}"
        );
        assert!(
            config_width > gpui_kit::px(200.0),
            "expected config section to re-expand to full width, got {config_width:?}"
        );
        assert!(
            mid_config_width > gpui_kit::px(5.0) && mid_config_width < config_width,
            "expected config section to animate smoothly during expand (0..{config_width:?}), got {mid_config_width:?}"
        );
        assert!(
            watch_width > gpui_kit::px(40.0),
            "expected toolbar watch controls to expand horizontally, got {watch_width:?}"
        );
        assert!(
            mid_watch_width > gpui_kit::px(5.0) && mid_watch_width < watch_width,
            "expected toolbar watch controls to animate smoothly during expand (0..{watch_width:?}), got {mid_watch_width:?}"
        );
        assert!(
            graph_height > gpui_kit::px(140.0),
            "expected graph container to expand vertically, got {graph_height:?}"
        );
        assert!(
            mid_graph_height > gpui_kit::px(5.0) && mid_graph_height < graph_height,
            "expected graph container to animate smoothly during expand (0..{graph_height:?}), got {mid_graph_height:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn radix_multi_slider_animates_selection_highlight_on_click(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    let parse_slider_pos = |label: Option<&str>| -> f32 {
        label
            .and_then(|value| value.strip_prefix("multi-slider:"))
            .and_then(|value| value.split(':').next())
            .and_then(|value| value.parse::<f32>().ok())
            .expect("expected multi-slider aria label with animated index")
    };

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("register-interface", cx);
        window.render_frame(cx);

        let initial = parse_slider_pos(window.find("register-address-radix-slider").label());
        assert!((initial - 0.0).abs() < 0.001, "initial={initial}");

        // Hovering 'b' highlights the skewed slot where the slider will land.
        let b_center = window.find("register-address-radix-b").bounds().center();
        let _ = window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseMoveEvent {
                position: b_center,
                pressed_button: None,
                modifiers: gpui_kit::Modifiers::default(),
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .find("register-address-radix-slider")
                .label()
                .is_some_and(|label| label.ends_with(":hover=2")),
            "expected hovering 'b' to highlight skewed slot 2, got {:?}",
            window.find("register-address-radix-slider").label()
        );

        // Click 'b' (index 2) to slide across from 'd' (0) -> 'b' (2).
        window.click("register-address-radix-b", cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let mid = parse_slider_pos(window.find("register-address-radix-slider").label());
        assert!(
            mid > 0.05 && mid < 1.95,
            "expected slider highlight to be mid-transition between 0 and 2, got {mid}"
        );
    })
    .unwrap();

    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let settled = parse_slider_pos(window.find("register-address-radix-slider").label());
        assert!(
            (settled - 2.0).abs() < 0.01,
            "expected slider highlight to settle at index 2, got {settled}"
        );

        // Verify clicking 'h' on a row's radix slider updates that row's radix.
        let panel = shell.read(cx).register_interfaces[0].clone();
        panel.update(cx, |panel, cx| {
            panel.add_register(0, window, cx);
        });
        window.render_frame(cx);
        window.click("register-row-0-radix-h", cx);
        window.render_frame(cx);
        assert_eq!(panel.read(cx).rows[0].value_state.radix, Radix::Hex);
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_row_drag_shrinks_source_grows_drop_placeholder_and_settles_solid(
    cx: &mut TestAppContext,
) {
    let (window_handle, shell) = workspace(cx);
    let parse_overlay = |label: Option<&str>| -> (f32, f32) {
        let rest = label
            .and_then(|s| s.strip_prefix("drag-overlay:"))
            .expect("expected drag-overlay aria label");
        let (y, a) = rest.split_once(':').expect("expected y:alpha");
        (y.parse().unwrap(), a.parse().unwrap())
    };
    let parse_spacer = |label: Option<&str>| -> f32 {
        label
            .and_then(|s| s.strip_prefix("drag-source-spacer:"))
            .and_then(|s| s.parse().ok())
            .expect("expected drag-source-spacer aria label")
    };
    let parse_slot = |label: Option<&str>| -> (f32, f32) {
        let rest = label
            .and_then(|s| s.strip_prefix("drop-slot:"))
            .expect("expected drop-slot aria label");
        let (h, a) = rest.split_once(':').expect("expected h:alpha");
        (h.parse().unwrap(), a.parse().unwrap())
    };

    let (panel, row1_height) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("register-interface", cx);
            window.render_frame(cx);
            let panel = shell.read(cx).register_interfaces[0].clone();
            panel.update(cx, |panel, cx| {
                for addr in 0..4 {
                    panel.add_register(addr, window, cx);
                }
            });
            window.render_frame(cx);

            let row1_bounds = window.find(("register-row", 1usize)).bounds();
            let handle1_bounds = window.find(("register-drag-handle", 1usize)).bounds();
            let grab_pt = handle1_bounds.center();

            // Grab Address 1 by its drag handle.
            let _ = window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseDownEvent {
                    button: gpui_kit::MouseButton::Left,
                    position: grab_pt,
                    modifiers: gpui_kit::Modifiers::default(),
                    click_count: 1,
                    first_mouse: false,
                }),
                cx,
            );
            window.render_frame(cx);

            let (_, alpha) = parse_overlay(window.find("register-drag-overlay").label());
            assert!(
                (alpha - 0.6).abs() < 0.02,
                "expected translucent drag overlay (0.6), got {alpha}"
            );
            assert!(
                window
                    .try_find(("register-drag-source-spacer", 1usize))
                    .is_some()
            );
            (panel, f32::from(row1_bounds.size.height))
        })
        .unwrap();

    // Advance clock: source row spacer shrinks smoothly out of the UI.
    cx.executor().advance_clock(Duration::from_millis(120));
    cx.run_until_parked();
    let slot2_center = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            let spacer_h =
                parse_spacer(window.find(("register-drag-source-spacer", 1usize)).label());
            assert!(
                spacer_h < row1_height * 0.5,
                "expected source row to shrink smoothly (initial {row1_height}), got {spacer_h}"
            );

            // Drag pointer onto drop slot 2 (between Address 2 and Address 3).
            let slot2_center = window
                .find(("register-drop-slot", 2usize))
                .bounds()
                .center();
            let _ = window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseMoveEvent {
                    position: slot2_center,
                    pressed_button: Some(gpui_kit::MouseButton::Left),
                    modifiers: gpui_kit::Modifiers::default(),
                }),
                cx,
            );
            window.render_frame(cx);
            slot2_center
        })
        .unwrap();

    // Advance clock: drop slot 2 grows to a full placeholder showing where Address 1 will land.
    cx.executor().advance_clock(Duration::from_millis(220));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let (slot_h, slot_alpha) = parse_slot(window.find(("register-drop-slot", 2usize)).label());
        assert!(
            slot_h > row1_height * 0.9,
            "expected hovered drop slot to grow to dragged row height (~{row1_height}), got {slot_h}"
        );
        assert!(
            slot_alpha > 0.9,
            "expected drop slot placeholder highlight to fade in, got {slot_alpha}"
        );

        // Release mouse button to start settle-into-place + solidification animation.
        let _ = window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::MouseUpEvent {
                button: gpui_kit::MouseButton::Left,
                position: slot2_center,
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
            }),
            cx,
        );
        window.render_frame(cx);
    })
    .unwrap();

    // Mid-settle: floating copy is still mounted and solidifying between 0.6 and 1.0.
    cx.executor().advance_clock(Duration::from_millis(80));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let (_, mid_alpha) = parse_overlay(window.find("register-drag-overlay").label());
        assert!(
            mid_alpha > 0.65 && mid_alpha < 0.99,
            "expected drag overlay to solidify mid-settle (0.6..1.0), got {mid_alpha}"
        );
    })
    .unwrap();

    // After settle completes: overlay unmounts and Address 1 is committed between 2 and 3.
    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(window.try_find("register-drag-overlay").is_none());
        let order: Vec<u32> = panel.read(cx).rows.iter().map(|r| r.address).collect();
        assert_eq!(order, vec![0, 2, 1, 3]);
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_row_styling_centers_address_sizes_wide_toggles_and_themes_switch(
    cx: &mut TestAppContext,
) {
    use gpui_kit::component::ActiveTheme;

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("register-interface", cx);
        window.render_frame(cx);

        let panel = shell.read(cx).register_interfaces[0].clone();
        panel.update(cx, |panel, cx| {
            panel.add_register(0, window, cx);
        });
        window.render_frame(cx);

        // Dark theme switch thumb uses muted_foreground when off and foreground when enabled.
        let theme = cx.theme();
        assert_eq!(
            theme.switch_thumb, theme.muted_foreground,
            "expected dark theme switch thumb to use muted_foreground"
        );
        assert_eq!(
            theme.tokens.switch_thumb.background,
            theme.muted_foreground.into(),
            "expected switch_thumb token to be reconciled with theme colors"
        );
        let (off_track, off_thumb) =
            crate::panels::register_interface::test_switch_colors(0.0, false, theme);
        let (on_track, on_thumb) =
            crate::panels::register_interface::test_switch_colors(1.0, false, theme);
        assert_eq!(off_track, theme.switch);
        assert_eq!(off_thumb, theme.muted_foreground);
        assert_eq!(on_track, theme.primary);
        assert_eq!(on_thumb, theme.foreground);

        // Address label is vertically centered within the row controls bar.
        let controls_bounds = window.find(("register-row-controls", 0usize)).bounds();
        let address_bounds = window.find(("register-row-address", 0usize)).bounds();
        let center_delta = (f32::from(address_bounds.center().y)
            - f32::from(controls_bounds.center().y))
        .abs();
        assert!(
            center_delta <= 2.0,
            "expected address ({address_bounds:?}) to be vertically centered inside controls ({controls_bounds:?}), delta={center_delta}"
        );

        // Watch and Graph toggle buttons match Read/Write height and use the wider ~70:45 aspect ratio.
        let read_height = window.find(("register-read", 0usize)).bounds().size.height;
        let write_height = window.find(("register-write", 0usize)).bounds().size.height;
        assert!(
            (f32::from(read_height) - f32::from(write_height)).abs() <= 0.5,
            "expected Read ({read_height:?}) and Write ({write_height:?}) to match height"
        );
        for id in [("register-watch", 0usize), ("register-graph", 0usize)] {
            let size = window.find(id).bounds().size;
            assert!(
                (f32::from(size.height) - f32::from(read_height)).abs() <= 0.5,
                "expected {id:?} height ({:?}) to match Read/Write height ({read_height:?})",
                size.height
            );
            let aspect = f32::from(size.width) / f32::from(size.height);
            assert!(
                (1.4..=1.7).contains(&aspect),
                "expected {id:?} to have ~1.56:1 aspect ratio, got {size:?} (aspect={aspect:.2})"
            );
        }

        // All buttons remain on the same single horizontal line without wrapping,
        // and the list overflows horizontally so it scrolls instead of wrapping.
        panel.update(cx, |panel, cx| {
            panel.show_labels = true;
            panel.show_config = true;
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();

    // Let label expand animation settle so the row reaches its full horizontal width.
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);

        let panel = shell.read(cx).register_interfaces[0].clone();
        let address_y = f32::from(window.find(("register-row-address", 0usize)).bounds().center().y);
        for id in [
            ("register-read", 0usize),
            ("register-write", 0usize),
            ("register-watch", 0usize),
            ("register-graph", 0usize),
            ("register-remove", 0usize),
        ] {
            let btn_bounds = window.find(id).bounds();
            let dy = (f32::from(btn_bounds.center().y) - address_y).abs();
            assert!(
                dy <= 2.0,
                "expected {id:?} ({btn_bounds:?}) to stay on the same single horizontal line as address (y={address_y}), dy={dy}"
            );
        }

        let scroll_handle = panel.read(cx).scroll_handle().clone();
        let max_x = scroll_handle.max_offset().x;
        assert!(
            max_x > gpui_kit::px(0.0),
            "expected narrow viewport with labels+config to scroll horizontally, got max_offset={:?}",
            scroll_handle.max_offset()
        );

        // Verify horizontal scroll offset applies cleanly on the rows list.
        scroll_handle.set_offset(gpui_kit::point(-max_x, gpui_kit::px(0.0)));
        window.render_frame(cx);
        assert!(
            scroll_handle.offset().x < gpui_kit::px(0.0),
            "expected horizontal scroll offset to advance, got {:?}",
            scroll_handle.offset()
        );
    })
    .unwrap();

    // Open a narrow workspace window to verify the top toolbar also stays on a single
    // horizontal line without wrapping and scrolls horizontally on overflow.
    let (narrow_window, narrow_shell) = workspace_with_width(cx, 700.);
    cx.update_window(narrow_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("register-interface", cx);
        window.render_frame(cx);

        let panel = narrow_shell.read(cx).register_interfaces[0].clone();
        let device_bottom = f32::from(window.find("register-device-selector").bounds().bottom());
        for id in [
            "register-connect-toggle",
            "register-add-address",
            "register-toggle-labels",
            "register-toggle-config",
        ] {
            let bottom = f32::from(window.find(id).bounds().bottom());
            assert!(
                (bottom - device_bottom).abs() <= 6.0,
                "expected toolbar item {id} to stay on one horizontal line (device bottom={device_bottom}, item bottom={bottom})"
            );
        }
        let toolbar_scroll = panel.read(cx).toolbar_scroll_handle().clone();
        let toolbar_max_x = toolbar_scroll.max_offset().x;
        assert!(
            toolbar_max_x > gpui_kit::px(0.0),
            "expected toolbar to overflow horizontally in narrow viewport, got max_offset={:?}",
            toolbar_scroll.max_offset()
        );
        toolbar_scroll.set_offset(gpui_kit::point(-toolbar_max_x, gpui_kit::px(0.0)));
        window.render_frame(cx);
        assert!(
            toolbar_scroll.offset().x < gpui_kit::px(0.0),
            "expected toolbar horizontal scroll offset to advance, got {:?}",
            toolbar_scroll.offset()
        );
    })
    .unwrap();
}
