use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    fs,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use alchitry_boards::Board;
use alchitry_interface::{Result as InterfaceResult, SerialDevice};
use gpui_kit::{
    AppContext, Entity, TestAppContext, WindowHandle,
    base::Root,
    component::ActiveTheme,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::{RegisterInterfacePanel, register_interface::Radix},
    services::{
        board_connections::BoardConnections,
        jobs::{JobEvent, JobHandle},
        settings::{SavedPane, SavedTab, load_project_workspace, project_workspace_path},
    },
    workspace::WorkspaceShell,
};

use super::support::{
    TestDirectory, fast_click, open_project_for_ui_test, project, workspace, workspace_with_width,
};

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

fn open_register_interface_panel(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    Entity<RegisterInterfacePanel>,
) {
    let (window_handle, shell) = workspace(cx);
    let panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            fast_click(window, "register-interface", cx);
            shell.read(cx).register_interfaces[0].clone()
        })
        .unwrap();
    (window_handle, shell, panel)
}

#[gpui_kit::test]
fn register_interface_opens_from_toolbar_and_persists_in_layout(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).register_interfaces.is_empty());

        fast_click(window, "register-interface", cx);
        assert_eq!(shell.read(cx).register_interfaces.len(), 1);
        assert!(window.try_find("register-interface-panel").is_some());

        // Clicking the toolbar button again focuses the existing singleton tab.
        fast_click(window, "register-interface", cx);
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
fn register_interface_connects_reads_writes_and_reorders_rows(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let (mock_device, mock_state) = MockRegisterSerial::new([(0, 10), (1, 0)], Some(0));

    cx.update_window(window_handle.into(), |_, window, cx| {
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_interface_watch_polls_live_samples_into_graph_and_resets(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let (mock_device, _mock_state) = MockRegisterSerial::new([(0, 11)], Some(0));

    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.connect_with_device(Box::new(mock_device), cx);
            panel.add_register(0, window, cx);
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_interface_animated_visibility_slides_horizontally_and_unmounts_when_hidden(
    cx: &mut TestAppContext,
) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let initial_config_width = cx
        .update_window(window_handle.into(), |_, window, cx| {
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
            fast_click(window, "register-toggle-config", cx);
            assert!(
                window
                    .try_find(("register-row-config-visibility", 0usize))
                    .is_some(),
                "configuration should stay mounted while animating out"
            );
            config_width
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
        fast_click(window, "register-toggle-labels", cx);
        fast_click(window, "register-toggle-config", cx);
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
fn register_address_input_defaults_empty_without_error_state(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let address_input = cx.update(|cx| panel.read(cx).address_input());

    // Starts empty without showing an error state so the "Address" placeholder is visible,
    // and Add stays disabled.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(address_input.read(cx).value().as_ref(), "");
        assert!(!panel.read(cx).address_is_invalid());
        assert_eq!(window.find("register-add-address").disabled(), Some(true));

        // Switching radix while empty preserves the empty non-error state.
        fast_click(window, "register-address-radix", cx);
        window.click(
            window
                .find_by_label("h  Hex")
                .path()
                .last()
                .unwrap()
                .clone(),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(address_input.read(cx).value().as_ref(), "");
        assert!(!panel.read(cx).address_is_invalid());
        assert_eq!(window.find("register-add-address").disabled(), Some(true));

        // Type invalid hex text.
        address_input.update(cx, |input, cx| {
            input.set_value("xyz", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(panel.read(cx).address_is_invalid());
        assert_eq!(window.find("register-add-address").disabled(), Some(true));

        // Type valid hex text: clears error and enables Add.
        address_input.update(cx, |input, cx| {
            input.set_value("1a", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!panel.read(cx).address_is_invalid());
        assert_ne!(window.find("register-add-address").disabled(), Some(true));

        // Clearing back to empty clears the error state and disables Add.
        address_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(address_input.read(cx).value().as_ref(), "");
        assert!(!panel.read(cx).address_is_invalid());
        assert_eq!(window.find("register-add-address").disabled(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_row_value_defaults_empty_without_error_and_disables_write(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let (mock_device, _mock_state) = MockRegisterSerial::new([(0, 0)], Some(0));

    let value_input = cx
        .update_window(window_handle.into(), |_, window, cx| {
            panel.update(cx, |panel, cx| {
                panel.connect_with_device(Box::new(mock_device), cx);
                panel.add_register(0, window, cx);
            });
            window.render_frame(cx);

            let row = &panel.read(cx).rows[0];
            assert_eq!(row.value_input.read(cx).value().as_ref(), "");
            assert!(!row.value_state.valid);
            assert!(!row.value_state.is_invalid_non_empty());
            assert_eq!(
                window.find(("register-write", 0usize)).disabled(),
                Some(true)
            );
            assert_ne!(
                window.find(("register-read", 0usize)).disabled(),
                Some(true)
            );
            row.value_input.clone()
        })
        .unwrap();

    // Typing an invalid value flags an error and keeps Write disabled.
    cx.update_window(window_handle.into(), |_, window, cx| {
        value_input.update(cx, |input, cx| {
            input.set_value("xyz", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(panel.read(cx).rows[0].value_state.is_invalid_non_empty());
        assert_eq!(
            window.find(("register-write", 0usize)).disabled(),
            Some(true)
        );

        // Typing a valid value clears the error and enables Write.
        value_input.update(cx, |input, cx| {
            input.set_value("42", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(panel.read(cx).rows[0].value_state.valid);
        assert!(!panel.read(cx).rows[0].value_state.is_invalid_non_empty());
        assert_ne!(
            window.find(("register-write", 0usize)).disabled(),
            Some(true)
        );

        // Clearing back to empty clears the error state and disables Write again.
        value_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(value_input.read(cx).value().as_ref(), "");
        assert!(!panel.read(cx).rows[0].value_state.valid);
        assert!(!panel.read(cx).rows[0].value_state.is_invalid_non_empty());
        assert_eq!(
            window.find(("register-write", 0usize)).disabled(),
            Some(true)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_value_and_address_inputs_use_embedded_radix_dropdowns(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        // Address radix selector is embedded inside the Address input well.
        assert!(window.try_find("register-address-radix").is_some());
        assert!(window.try_find("register-address-radix-slider").is_none());

        panel.update(cx, |panel, cx| {
            panel.add_register(0, window, cx);
        });
        window.render_frame(cx);

        // Row value radix selector is embedded inside the Value input well, not a separate slider.
        assert!(window.try_find("register-row-0-radix").is_some());
        assert!(window.try_find("register-row-0-radix-slider").is_none());
        assert_eq!(panel.read(cx).rows[0].value_state.radix, Radix::Decimal);

        // Switch row 0 to Binary via the embedded radix dropdown.
        fast_click(window, "register-row-0-radix", cx);
        window.click(
            window
                .find_by_label("b  Binary")
                .path()
                .last()
                .unwrap()
                .clone(),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(panel.read(cx).rows[0].value_state.radix, Radix::Binary);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("popup-menu").is_none());

        // Switch row 0 to Hex via the embedded radix dropdown.
        fast_click(window, "register-row-0-radix", cx);
        window.click(
            window
                .find_by_label("h  Hex")
                .path()
                .last()
                .unwrap()
                .clone(),
            cx,
        );
        window.render_frame(cx);
        assert_eq!(panel.read(cx).rows[0].value_state.radix, Radix::Hex);
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_row_drag_shrinks_source_grows_drop_placeholder_and_settles_solid(
    cx: &mut TestAppContext,
) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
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

    let row1_height = cx
        .update_window(window_handle.into(), |_, window, cx| {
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
            f32::from(row1_bounds.size.height)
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
fn register_row_controls_align_and_size_toggle_buttons(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.add_register(0, window, cx);
        });
        window.render_frame(cx);

        // Dark theme keeps switch_thumb reconciled, while tactile labs_switch renders a
        // recessed-well off track -> primary gold on track with a raised bright thumb.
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
        assert_eq!(
            off_track,
            crate::ui::input_well_background(theme.is_dark(), false, false, false)
        );
        assert_eq!(on_track, theme.primary);
        assert!(
            off_thumb.l > off_track.l && on_thumb.l >= off_thumb.l,
            "expected raised switch thumb ({off_thumb:?} -> {on_thumb:?}) to stand out against recessed track ({off_track:?})"
        );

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
        for id in [
            ("register-watch", 0usize),
            ("register-graph", 0usize),
            ("register-bits", 0usize),
        ] {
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_rows_and_toolbar_scroll_horizontally_without_wrapping(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.add_register(0, window, cx);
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

        let address_y = f32::from(
            window
                .find(("register-row-address", 0usize))
                .bounds()
                .center()
                .y,
        );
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
        fast_click(window, "register-interface", cx);

        let panel = narrow_shell.read(cx).register_interfaces[0].clone();
        let device_bottom = f32::from(window.find("register-device-selector").bounds().bottom());
        for id in [
            "register-connect-toggle",
            "register-auto-reconnect-toggle",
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

#[gpui_kit::test]
fn register_interface_auto_disconnects_and_reconnects_around_fpga_load(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_proj_dir, project_path) = project();
    let (window_handle, shell) = workspace(cx);

    let device_available = Rc::new(Cell::new(true));
    let connect_count = Rc::new(Cell::new(0usize));
    let load_senders: Rc<RefCell<Vec<async_channel::Sender<JobEvent>>>> =
        Rc::new(RefCell::new(Vec::new()));

    let device_available_hook = device_available.clone();
    let connect_count_hook = connect_count.clone();
    let load_senders_hook = load_senders.clone();

    let panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.test_load_hook = Some(Rc::new(RefCell::new(move |_target| {
                    let (tx, job) = JobHandle::for_test();
                    load_senders_hook.borrow_mut().push(tx);
                    job
                })));
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            let project_board = shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .and_then(|s| s.info.board)
                .expect("test project should have a target board");
            BoardConnections::set_boards_for_test(&[project_board], cx);
            window.render_frame(cx);
            fast_click(window, "register-interface", cx);

            // Board dropdown auto-populates from BoardConnections and has no Refresh item.
            fast_click(window, "register-device-selector", cx);
            assert!(window.try_find_by_label("Refresh").is_none());
            fast_click(window, "register-device-selector", cx);

            let panel = shell.read(cx).register_interfaces[0].clone();
            panel.update(cx, |panel, cx| {
                panel.test_connect_hook =
                    Some(Rc::new(RefCell::new(move |_board, _index, _baud| {
                        let n = connect_count_hook.get() + 1;
                        connect_count_hook.set(n);
                        if device_available_hook.get() {
                            let (mock_device, _) =
                                MockRegisterSerial::new([(0, (n * 100) as i32)], None);
                            Ok(Box::new(mock_device) as Box<dyn SerialDevice>)
                        } else {
                            Err("device unplugged".to_owned())
                        }
                    })));
                panel.set_selected_device_for_test(Some((Board::Au, 0)), cx);
                panel.connect_for_test(cx);
                panel.add_register(0, window, cx);
                panel.trigger_read(0, cx);
            });
            window.render_frame(cx);
            assert!(panel.read(cx).auto_reconnect_on_load());
            let reconnect_btn = window.find("register-auto-reconnect-toggle");
            assert_eq!(reconnect_btn.label(), Some("Reconnect on load"));
            assert_eq!(reconnect_btn.checked(), Some(true));
            assert!(panel.read(cx).is_connected());
            assert!(panel.read(cx).rows[0].running);
            assert_eq!(connect_count.get(), 1);
            panel
        })
        .unwrap();

    // 1. Start a mocked LoadToRam job: register interface pauses gracefully and clears running flag.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            let (tx, job) = JobHandle::for_test();
            load_senders.borrow_mut().push(tx);
            shell.launch_load_job(job, window, cx);
        });
        window.render_frame(cx);
        assert!(!panel.read(cx).is_connected());
        assert!(!panel.read(cx).rows[0].running);
        assert_eq!(panel.read(cx).status(), "Paused during FPGA load…");
    })
    .unwrap();

    // Complete load job: register interface automatically reconnects and reads work on the new session.
    let first_sender = load_senders.borrow_mut().remove(0);
    first_sender
        .send_blocking(JobEvent::Finished {
            message: "Loaded RAM".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(panel.read(cx).is_connected());
        assert_eq!(panel.read(cx).status(), "Reconnected");
        assert_eq!(connect_count.get(), 2);

        panel.update(cx, |panel, cx| {
            panel.trigger_read(0, cx);
            panel.step_test_device(cx);
        });
        window.render_frame(cx);
        assert_eq!(panel.read(cx).rows[0].value_state.value, 200);
    })
    .unwrap();

    // 2. Device disappears during EraseFlash load: reconnect reports clean error status.
    device_available.set(false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        fast_click(window, "erase", cx);
        assert!(!panel.read(cx).is_connected());
        assert_eq!(panel.read(cx).status(), "Paused during FPGA load…");
    })
    .unwrap();

    let second_sender = load_senders.borrow_mut().remove(0);
    second_sender
        .send_blocking(JobEvent::Finished {
            message: "Flash erased".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(!panel.read(cx).is_connected());
        assert_eq!(
            panel.read(cx).status(),
            "Reconnect failed: device unplugged"
        );
    })
    .unwrap();

    // 3. Disabling "Reconnect on load" leaves the register interface connected during load.
    device_available.set(true);
    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| panel.connect_for_test(cx));
        window.render_frame(cx);
        assert!(panel.read(cx).is_connected());

        let reconnect_before = window.find("register-auto-reconnect-toggle").bounds();
        fast_click(window, "register-auto-reconnect-toggle", cx);
        assert!(!panel.read(cx).auto_reconnect_on_load());
        let reconnect_after = window.find("register-auto-reconnect-toggle");
        assert_eq!(reconnect_after.checked(), Some(false));
        assert_eq!(
            reconnect_before.size,
            reconnect_after.bounds().size,
            "register-auto-reconnect-toggle size changed when toggled"
        );

        shell.update(cx, |shell, cx| {
            let (tx, job) = JobHandle::for_test();
            load_senders.borrow_mut().push(tx);
            shell.launch_load_job(job, window, cx);
        });
        window.render_frame(cx);
        assert!(panel.read(cx).is_connected());
        assert_eq!(panel.read(cx).status(), "Connected");
    })
    .unwrap();

    let third_sender = load_senders.borrow_mut().remove(0);
    third_sender
        .send_blocking(JobEvent::Finished {
            message: "Done".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn register_interface_auto_saves_reloads_and_imports_project_register_maps(
    cx: &mut TestAppContext,
) {
    let (_proj1_dir, proj1_path) = project();
    let proj1_root = proj1_path.parent().unwrap().to_path_buf();
    let proj1_workspace_path = project_workspace_path(&proj1_root);
    assert_eq!(proj1_workspace_path, proj1_root.join("workspace.json"));
    let (_proj2_dir, proj2_path) = project();
    let export_dir = TestDirectory::new();
    let shared_map_path = export_dir.0.join("shared_map.json");

    let (window_handle, shell) = workspace(cx);
    let panel = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, proj1_path.clone(), window, cx);
            });
            window.render_frame(cx);
            assert!(
                load_project_workspace(&proj1_root)
                    .unwrap()
                    .and_then(|ws| ws.register_interface)
                    .is_none()
            );

            fast_click(window, "register-interface", cx);
            let panel = shell.read(cx).register_interfaces[0].clone();

            // Add registers and edit labels, radix, signedness, fractional bits, watch/graph/bits
            // flags, and row ordering; every edit should auto-save to `workspace.json`.
            fast_click(window, "register-toggle-labels", cx);
            panel.update(cx, |panel, cx| {
                panel.add_register(0, window, cx);
                panel.add_register(4, window, cx);
            });
            window.render_frame(cx);

            fast_click(window, "register-row-0-radix", cx);
            window.click(
                window
                    .find_by_label("h  Hex")
                    .path()
                    .last()
                    .unwrap()
                    .clone(),
                cx,
            );
            window.render_frame(cx);
            fast_click(window, ("register-signed", 4usize), cx);
            let (label0, label1, frac1) = {
                let state = panel.read(cx);
                (
                    state.rows[0].label_input.clone(),
                    state.rows[1].label_input.clone(),
                    state.rows[1].frac_bits_input.clone(),
                )
            };
            label0.update(cx, |input, cx| {
                input.set_value("Control", window, cx);
                cx.emit(gpui_kit::component::input::InputEvent::Change);
            });
            label1.update(cx, |input, cx| {
                input.set_value("PID Gain", window, cx);
                cx.emit(gpui_kit::component::input::InputEvent::Change);
            });
            frac1.update(cx, |input, cx| {
                input.set_value("4", window, cx);
                cx.emit(gpui_kit::component::input::InputEvent::Change);
            });
            panel
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.toggle_watch(0, cx);
            panel.toggle_bits(0, cx);
            panel.toggle_graph(4, cx);
            panel.reorder_row(4, 0, cx);
        });
        window.render_frame(cx);
        assert!(
            proj1_workspace_path.is_file(),
            "expected auto-saved project workspace at {}",
            proj1_workspace_path.display()
        );
        let saved_ws = load_project_workspace(&proj1_root)
            .unwrap()
            .expect("workspace.json should load cleanly");
        assert!(
            saved_ws.editor_layout.is_some(),
            "IDE editor layout should coexist with register settings in workspace.json"
        );
        assert!(
            saved_ws.register_interface.is_some(),
            "register interface settings should be persisted in workspace.json"
        );

        // Close and reopen Register Interface: everything must be restored from `workspace.json`.
        let panel_id = panel.entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_register_interface(panel_id, window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).register_interfaces.is_empty());

        fast_click(window, "register-interface", cx);
        let reloaded = shell.read(cx).register_interfaces[0].clone();
        {
            let state = reloaded.read(cx);
            assert!(state.show_labels);
            assert!(state.show_config);
            assert_eq!(state.rows.len(), 2);

            assert_eq!(state.rows[0].address, 4);
            assert_eq!(state.rows[0].label_input.read(cx).value(), "PID Gain");
            assert_eq!(state.rows[0].value_state.radix, Radix::Decimal);
            assert!(state.rows[0].value_state.signed);
            assert_eq!(state.rows[0].value_state.fractional_bits, 4);
            assert!(state.rows[0].show_graph);
            assert!(!state.rows[0].watching);
            assert!(!state.rows[0].show_bits);

            assert_eq!(state.rows[1].address, 0);
            assert_eq!(state.rows[1].label_input.read(cx).value(), "Control");
            assert_eq!(state.rows[1].value_state.radix, Radix::Hex);
            assert!(!state.rows[1].value_state.signed);
            assert_eq!(state.rows[1].value_state.fractional_bits, 0);
            assert!(state.rows[1].watching);
            assert!(!state.rows[1].show_graph);
            assert!(state.rows[1].show_bits);
        }

        // Save Map As… to an external path, Clear All Registers, then Load Map… back.
        reloaded.update(cx, |panel, cx| {
            panel.save_map_to_path(&shared_map_path, cx).unwrap();
            panel.clear_all_registers(cx);
        });
        window.render_frame(cx);
        assert!(reloaded.read(cx).rows.is_empty());

        reloaded.update(cx, |panel, cx| {
            panel
                .load_map_from_path(&shared_map_path, window, cx)
                .unwrap();
        });
        window.render_frame(cx);
        assert_eq!(
            reloaded
                .read(cx)
                .rows
                .iter()
                .map(|r| r.address)
                .collect::<Vec<_>>(),
            vec![4, 0]
        );
        assert!(reloaded.read(cx).status().contains("Loaded 2 register(s)"));

        // Switching to another project with no saved map resets the open panel cleanly.
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, proj2_path.clone(), window, cx);
        });
        window.render_frame(cx);
        assert!(reloaded.read(cx).rows.is_empty());
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_interface_bitfield_strip_toggles_bits_and_writes_to_device(cx: &mut TestAppContext) {
    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let (mock_device, mock_state) = MockRegisterSerial::new([(0, 0)], None);

    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.connect_with_device(Box::new(mock_device), cx);
            panel.add_register(0, window, cx);
        });
        window.render_frame(cx);

        // Switch row 0 to Hex and verify the bitfield strip starts collapsed.
        fast_click(window, "register-row-0-radix", cx);
        window.click(
            window
                .find_by_label("h  Hex")
                .path()
                .last()
                .unwrap()
                .clone(),
            cx,
        );
        window.render_frame(cx);
        assert!(
            window
                .try_find(("register-row-bits-visibility", 0usize))
                .is_none()
        );

        // Expand the 32-bit bitfield strip by clicking the row's Bits toggle button.
        fast_click(window, ("register-bits", 0usize), cx);
        assert!(
            window
                .try_find(("register-row-bits-visibility", 0usize))
                .is_some()
        );
    })
    .unwrap();

    // Let the expand animation settle so all 32 bit toggle buttons are laid out.
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);

        assert!(
            window
                .try_find(("register-bitfield-strip", 0usize))
                .is_some()
        );
        assert_eq!(window.find("register-bit-0-0").checked(), Some(false));
        assert_eq!(window.find("register-bit-0-31").checked(), Some(false));

        // Clicking bit 0 flips LSB and writes 0x00000001 to the connected mock device.
        fast_click(window, "register-bit-0-0", cx);
        panel.update(cx, |panel, cx| panel.step_test_device(cx));
        window.render_frame(cx);

        assert_eq!(panel.read(cx).rows[0].value_state.value, 1);
        assert_eq!(panel.read(cx).rows[0].value_input.read(cx).value(), "1");
        assert_eq!(mock_state.lock().unwrap().registers.get(&0), Some(&1));
        assert_eq!(window.find("register-bit-0-0").checked(), Some(true));

        // Clicking bit 31 sets MSB and writes 0x80000001 to the mock device.
        fast_click(window, "register-bit-0-31", cx);
        panel.update(cx, |panel, cx| panel.step_test_device(cx));
        window.render_frame(cx);

        let expected = 0x8000_0001u32 as i32;
        assert_eq!(panel.read(cx).rows[0].value_state.value, expected);
        assert_eq!(
            panel.read(cx).rows[0].value_input.read(cx).value(),
            "80000001"
        );
        assert_eq!(
            mock_state.lock().unwrap().registers.get(&0),
            Some(&expected)
        );
        assert_eq!(window.find("register-bit-0-31").checked(), Some(true));

        // Clicking bit 0 again clears it and writes 0x80000000.
        fast_click(window, "register-bit-0-0", cx);
        panel.update(cx, |panel, cx| panel.step_test_device(cx));
        window.render_frame(cx);

        let cleared_lsb = 0x8000_0000u32 as i32;
        assert_eq!(panel.read(cx).rows[0].value_state.value, cleared_lsb);
        assert_eq!(
            mock_state.lock().unwrap().registers.get(&0),
            Some(&cleared_lsb)
        );

        // When disconnected, flipping bits still updates the local formatted value without writing.
        panel.update(cx, |panel, cx| panel.disconnect(cx));
        window.render_frame(cx);
        fast_click(window, "register-bit-0-4", cx);

        let local_next = 0x8000_0010u32 as i32;
        assert_eq!(panel.read(cx).rows[0].value_state.value, local_next);
        assert_eq!(
            panel.read(cx).rows[0].value_input.read(cx).value(),
            "80000010"
        );
        assert_eq!(
            mock_state.lock().unwrap().registers.get(&0),
            Some(&cleared_lsb)
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_interface_exports_captured_graph_samples_to_csv(cx: &mut TestAppContext) {
    let export_dir = TestDirectory::new();
    let row_csv_path = export_dir.0.join("reg0.csv");
    let all_csv_path = export_dir.0.join("all_regs.csv");

    let (window_handle, _shell, panel) = open_register_interface_panel(cx);
    let (mock_device, _mock_state) = MockRegisterSerial::new([(0, 16), (1, -4)], Some(0));

    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.connect_with_device(Box::new(mock_device), cx);
            panel.add_register(0, window, cx);
            panel.add_register(1, window, cx);
            panel.rows[1].value_state.set_signed(true);
            panel.toggle_watch(0, cx);
            panel.toggle_watch(1, cx);
            panel.toggle_graph(0, cx);
            panel.toggle_graph(1, cx);
        });
        let (label0, frac0, label1) = {
            let state = panel.read(cx);
            (
                state.rows[0].label_input.clone(),
                state.rows[0].frac_bits_input.clone(),
                state.rows[1].label_input.clone(),
            )
        };
        label0.update(cx, |input, cx| {
            input.set_value("Counter", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
        frac0.update(cx, |input, cx| {
            input.set_value("2", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
        label1.update(cx, |input, cx| {
            input.set_value("Offset", window, cx);
            cx.emit(gpui_kit::component::input::InputEvent::Change);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Before capturing samples, per-row Export CSV is disabled and toolbar Export All is hidden.
        assert_eq!(
            window
                .find(("register-graph-export-csv", 0usize))
                .disabled(),
            Some(true)
        );
        assert!(window.try_find("register-export-all-csv").is_none());

        // Capture 3 live polling batches.
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(2));
            panel.update(cx, |panel, cx| panel.step_test_device(cx));
            window.render_frame(cx);
        }

        // Export CSV buttons become enabled/visible once samples arrive.
        assert_ne!(
            window
                .find(("register-graph-export-csv", 0usize))
                .disabled(),
            Some(true)
        );
        assert!(window.try_find("register-export-all-csv").is_some());

        // Export single row 0 (fractional_bits = 2: 16 -> 4.0, 17 -> 4.25, 18 -> 4.5).
        let row_count = panel
            .update(cx, |panel, cx| {
                panel.export_row_csv_to_path(0, &row_csv_path, cx)
            })
            .unwrap();
        assert_eq!(row_count, 3);
        let row_csv = fs::read_to_string(&row_csv_path).unwrap();
        let row_lines: Vec<&str> = row_csv.lines().collect();
        assert_eq!(row_lines.len(), 4);
        assert_eq!(row_lines[0], "time_s,raw_u32,hex,formatted_value");
        assert!(
            row_lines[1].ends_with(",16,0x00000010,4.0"),
            "{}",
            row_lines[1]
        );
        assert!(
            row_lines[2].ends_with(",17,0x00000011,4.25"),
            "{}",
            row_lines[2]
        );
        assert!(
            row_lines[3].ends_with(",18,0x00000012,4.5"),
            "{}",
            row_lines[3]
        );

        // Export all graphs combined.
        let all_count = panel
            .update(cx, |panel, cx| {
                panel.export_all_graphs_csv_to_path(&all_csv_path, cx)
            })
            .unwrap();
        assert_eq!(all_count, 6);
        let all_csv = fs::read_to_string(&all_csv_path).unwrap();
        let all_lines: Vec<&str> = all_csv.lines().collect();
        assert_eq!(all_lines.len(), 7);
        assert_eq!(
            all_lines[0],
            "address,label,time_s,raw_u32,hex,formatted_value"
        );
        assert!(all_lines[1].starts_with("0,Counter,"), "{}", all_lines[1]);
        assert!(
            all_lines[4].starts_with("1,Offset,")
                && all_lines[4].ends_with(",4294967292,0xFFFFFFFC,-4"),
            "{}",
            all_lines[4]
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn register_graph_canvas_drag_scrolls_both_axes_with_momentum(cx: &mut TestAppContext) {
    use gpui_kit::test::TestEventExt as _;

    let (window_handle, _shell, panel) = open_register_interface_panel(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| {
            // Create 6 register rows with expanded graphs so the list overflows vertically.
            for addr in 0..6u32 {
                panel.add_register(addr, window, cx);
                panel.toggle_graph(addr, cx);
                let mut data = panel.rows[addr as usize].graph_data.borrow_mut();
                for sample in 0..200 {
                    data.push(sample as f64 * 0.1, sample * 10);
                }
            }
        });
        window.render_frame(cx);
    })
    .unwrap();

    // Let graph expand animations settle so all graphs have full height and vertical overflow.
    cx.executor().advance_clock(Duration::from_secs(2));
    cx.run_until_parked();
    let drag_start = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
            let bounds = window.find(("register-graph-container", 0usize)).bounds();
            // Aim inside the plot area below the 28px graph header.
            gpui_kit::point(bounds.center().x, bounds.origin.y + gpui_kit::px(90.0))
        })
        .unwrap();

    let read_state = |cx: &mut TestAppContext| -> (f64, f32) {
        cx.update_window(window_handle.into(), |_, _, cx| {
            let x_offset = panel.read(cx).graph_link.borrow().x_offset;
            let scroll_y = f32::from(panel.read(cx).scroll_handle().offset().y);
            (x_offset, scroll_y)
        })
        .unwrap()
    };

    let (initial_x_offset, initial_scroll_y) = read_state(cx);
    assert!(
        initial_x_offset > 5.0,
        "expected graph to follow latest end initially, got x_offset={initial_x_offset}"
    );
    assert!(initial_scroll_y.abs() < 1.0);

    // Diagonal fling (drag right & up): pans earlier in time (x_offset decreases)
    // and scrolls the register list downward (scroll_y becomes negative).
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.pointer_move(drag_start, None, cx);
        window.pointer_down(drag_start, gpui_kit::MouseButton::Left, cx);
    })
    .unwrap();
    for step in 1..=3 {
        cx.executor().advance_clock(Duration::from_millis(16));
        let pos = gpui_kit::point(
            drag_start.x + gpui_kit::px(step as f32 * 24.0),
            drag_start.y - gpui_kit::px(step as f32 * 20.0),
        );
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(pos, Some(gpui_kit::MouseButton::Left), cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    cx.update_window(window_handle.into(), |_, window, cx| {
        let up_pos = gpui_kit::point(
            drag_start.x + gpui_kit::px(72.0),
            drag_start.y - gpui_kit::px(60.0),
        );
        window.pointer_up(up_pos, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();

    let (after_drag_x, after_drag_y) = read_state(cx);
    assert!(
        after_drag_x < initial_x_offset - 0.3,
        "expected rightward drag to pan earlier in time (initial={initial_x_offset}, after={after_drag_x})"
    );
    assert!(
        after_drag_y < -20.0,
        "expected upward drag on register graph to scroll register list down (got {after_drag_y})"
    );

    for _ in 0..40 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    let (final_x, final_y) = read_state(cx);
    assert!(
        final_x < after_drag_x - 0.5,
        "expected horizontal momentum coasting on register graph (drag={after_drag_x}, final={final_x})"
    );
    assert!(
        final_y < after_drag_y - 25.0,
        "expected vertical momentum coasting on register list (drag={after_drag_y}, final={final_y})"
    );

    // Discrete mouse-wheel scroll (`ScrollDelta::Lines`, handled in SmoothScrollArea capture phase)
    // during an active diagonal graph fling must cancel both horizontal and vertical graph momentum.
    let wheel_pos = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let bounds = window.find(("register-graph-container", 1usize)).bounds();
            let pos = gpui_kit::point(bounds.center().x, bounds.origin.y + gpui_kit::px(90.0));
            window.pointer_move(pos, None, cx);
            window.pointer_down(pos, gpui_kit::MouseButton::Left, cx);
            pos
        })
        .unwrap();
    for step in 1..=3 {
        cx.executor().advance_clock(Duration::from_millis(16));
        let pos = gpui_kit::point(
            wheel_pos.x + gpui_kit::px(step as f32 * 24.0),
            wheel_pos.y - gpui_kit::px(step as f32 * 20.0),
        );
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.pointer_move(pos, Some(gpui_kit::MouseButton::Left), cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    cx.update_window(window_handle.into(), |_, window, cx| {
        let up_pos = gpui_kit::point(
            wheel_pos.x + gpui_kit::px(72.0),
            wheel_pos.y - gpui_kit::px(60.0),
        );
        window.pointer_up(up_pos, gpui_kit::MouseButton::Left, cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor().advance_clock(Duration::from_millis(16));
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        assert!(
            panel.read(cx).is_graph_momentum_active(),
            "expected diagonal fling to be actively coasting before wheel event"
        );
        // Dispatch a discrete line-based wheel event over the scrollable register list.
        window.dispatch_event(
            gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                position: wheel_pos,
                delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -1.0)),
                modifiers: window.modifiers(),
                ..Default::default()
            }),
            cx,
        );
        window.render_frame(cx);
        assert!(
            !panel.read(cx).is_graph_momentum_active(),
            "expected capture-phase SmoothScrollArea wheel event to stop graph fling momentum"
        );
    })
    .unwrap();
    let x_after_wheel = read_state(cx).0;
    for _ in 0..10 {
        cx.executor().advance_clock(Duration::from_millis(16));
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.simulate_next_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }
    let x_after_frames = read_state(cx).0;
    assert!(
        (x_after_frames - x_after_wheel).abs() < 1e-6,
        "expected discrete wheel event to cancel horizontal graph momentum (at_wheel={x_after_wheel}, after={x_after_frames})"
    );
}
