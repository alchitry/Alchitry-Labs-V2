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

use super::support::workspace;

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

            // Not connected yet => pulsing link indicator is absent.
            assert!(window.try_find("register-interface-link-indicator").is_none());

            // Connect to the mock FPGA register device.
            panel.update(cx, |panel, cx| {
                panel.connect_with_device(Box::new(mock_device), cx);
                panel.add_register(0, window, cx);
                panel.add_register(1, window, cx);
            });
            window.render_frame(cx);

            assert!(panel.read(cx).is_connected());
            assert_eq!(panel.read(cx).status(), "Connected");
            assert!(window.try_find("register-interface-link-indicator").is_some());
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
            assert!(window.try_find(("register-graph-container", 0usize)).is_some());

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
            assert!(window.try_find("register-interface-link-indicator").is_none());
            panel
        })
        .unwrap();
    let _ = panel;
}
