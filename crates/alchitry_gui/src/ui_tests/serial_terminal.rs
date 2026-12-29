use std::{
    cell::{Cell, RefCell},
    fs,
    rc::Rc,
};

use alchitry_boards::Board;
use gpui_kit::{
    AppContext, EntityInputHandler, Focusable, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::serial_terminal::{ClearSerialTerminal, DisplayMode, Timestamp},
    services::{
        board_connections::BoardConnections,
        jobs::{JobEvent, JobHandle},
        settings::{SavedPane, SavedTab},
    },
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

#[gpui_kit::test]
fn serial_terminal_opens_from_toolbar_focuses_singleton_and_persists_in_layout(
    cx: &mut TestAppContext,
) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(shell.read(cx).serial_terminals.is_empty());

        window.click("serial-terminal", cx);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).serial_terminals.len(), 1);
        assert!(window.try_find("serial-terminal-text").is_some());
        assert!(window.try_find("serial-device-selector").is_some());
        assert!(window.try_find("serial-connect-toggle").is_some());
        assert!(window.try_find("serial-send-input-wrap").is_none());
        assert!(window.try_find("serial-send-button").is_none());

        // Clicking the toolbar button again focuses the existing singleton tab.
        window.click("serial-terminal", cx);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).serial_terminals.len(), 1);

        // Layout capture includes SavedTab::SerialTerminal.
        let layout = shell
            .read(cx)
            .capture_editor_layout(cx)
            .expect("captured layout");
        let SavedPane::Tabs { tabs, .. } = &layout.center else {
            panic!("expected single tab group, got {:?}", layout.center);
        };
        assert!(tabs.contains(&SavedTab::SerialTerminal));

        // Closing the tab removes it from workspace state.
        let panel_id = shell.read(cx).serial_terminals[0].entity_id();
        shell.update(cx, |shell, cx| {
            shell.close_serial_terminal(panel_id, window, cx);
        });
        window.render_frame(cx);
        assert!(shell.read(cx).serial_terminals.is_empty());

        // Restoring the captured layout recreates the Serial Terminal tab.
        let restored = shell.update(cx, |shell, cx| {
            shell.restore_editor_layout(&layout, window, cx)
        });
        assert!(restored);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).serial_terminals.len(), 1);
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn serial_terminal_connect_without_board_stays_disconnected(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("serial-terminal", cx);
        window.render_frame(cx);
        assert_eq!(shell.read(cx).serial_terminals.len(), 1);

        assert_eq!(
            window.find("serial-connect-toggle").label(),
            Some("Connect")
        );
        assert_ne!(window.find("serial-device-selector").disabled(), Some(true));

        // Attempting to connect with no selected board keeps the terminal disconnected.
        window.click("serial-connect-toggle", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("serial-connect-toggle").label(),
            Some("Connect")
        );
        assert_ne!(window.find("serial-device-selector").disabled(), Some(true));
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn serial_terminal_search_bar_is_find_only_and_clear_action_clears_output(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    let editor = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            window.click("serial-terminal", cx);
            window.render_frame(cx);
            let panel = shell.read(cx).serial_terminals[0].clone();
            let editor = panel.read(cx).editor.clone();
            editor.update(cx, |state, cx| {
                state.set_readonly(false, cx);
                state.replace_text_in_range(
                    Some(0..0),
                    "boot ok\npacket 0x42\npacket 0x43\n",
                    window,
                    cx,
                );
                state.set_readonly(true, cx);
            });
            window.render_frame(cx);
            editor
        })
        .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        // Editor is read-only and rejects typed input when disconnected.
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        let before = editor.read(cx).value().to_string();
        window.input("ignored", cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), before);

        // Open search bar with Ctrl/Cmd+F: find-only mode hides replace toggle.
        window.press(&mod_key("f"), cx);
        window.render_frame(cx);
        assert!(window.try_find("search-panel").is_some());
        assert!(window.try_find("search-replace-mode").is_none());

        // Replace shortcut must not open replace controls on read-only terminal output.
        let replace_shortcut = mod_key("r");
        window.press(&replace_shortcut, cx);
        window.render_frame(cx);
        assert!(window.try_find("search-replace-input").is_none());

        window.input("packet", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("search-match-count").is_some());
        window.press("escape", cx);
        window.render_frame(cx);
        assert!(window.try_find("search-panel").is_none());

        // Dispatch ClearSerialTerminal on the focused terminal editor.
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.dispatch_action(Box::new(ClearSerialTerminal), cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), "");
    })
    .unwrap();
}

#[gpui_kit::test]
fn serial_terminal_switches_display_modes_timestamps_and_autoscroll(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("serial-terminal", cx);
        window.render_frame(cx);

        let panel = shell.read(cx).serial_terminals[0].clone();
        let editor = panel.read(cx).editor.clone();
        let ts = Timestamp::from_hms_millis(12, 34, 56, 789);
        panel.update(cx, |panel, cx| {
            panel.feed_rx_for_test(b"Hi!\n", ts, cx);
        });
        window.render_frame(cx);

        // Default ASCII mode without timestamps.
        assert_eq!(panel.read(cx).display_mode(), DisplayMode::Ascii);
        assert!(!panel.read(cx).show_timestamps());
        assert_eq!(editor.read(cx).value().as_ref(), "Hi!\n");

        // Switch to Hex mode.
        window.click("serial-mode-hex", cx);
        window.render_frame(cx);
        assert_eq!(panel.read(cx).display_mode(), DisplayMode::Hex);
        assert_eq!(editor.read(cx).value().as_ref(), "48 69 21 0A");

        // Switch to Hex + ASCII mode.
        window.click("serial-mode-hex-ascii", cx);
        window.render_frame(cx);
        assert_eq!(panel.read(cx).display_mode(), DisplayMode::HexAscii);
        assert_eq!(
            editor.read(cx).value().as_ref(),
            "00000000  48 69 21 0A                                       |Hi!.|"
        );

        // Enable timestamps and verify formatting across Hex+ASCII, Hex, and ASCII modes.
        window.click("serial-timestamps-toggle", cx);
        window.render_frame(cx);
        assert!(panel.read(cx).show_timestamps());
        assert_eq!(
            editor.read(cx).value().as_ref(),
            "[12:34:56.789] 00000000  48 69 21 0A                                       |Hi!.|"
        );

        window.click("serial-mode-hex", cx);
        window.render_frame(cx);
        assert_eq!(
            editor.read(cx).value().as_ref(),
            "[12:34:56.789] 48 69 21 0A"
        );

        window.click("serial-mode-ascii", cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), "[12:34:56.789] Hi!\n");

        // Auto-Scroll is active and highlighted by default, and clicking toggles its highlight
        // while keeping the same "Auto-Scroll" label.
        assert!(panel.read(cx).auto_scroll());
        let autoscroll = window.find("serial-autoscroll-toggle");
        assert_eq!(autoscroll.label(), Some("Auto-Scroll"));
        assert_eq!(autoscroll.checked(), Some(true));

        window.click("serial-autoscroll-toggle", cx);
        window.render_frame(cx);
        assert!(!panel.read(cx).auto_scroll());
        let autoscroll = window.find("serial-autoscroll-toggle");
        assert_eq!(autoscroll.label(), Some("Auto-Scroll"));
        assert_eq!(autoscroll.checked(), Some(false));

        window.click("serial-autoscroll-toggle", cx);
        window.render_frame(cx);
        assert!(panel.read(cx).auto_scroll());
        let autoscroll = window.find("serial-autoscroll-toggle");
        assert_eq!(autoscroll.label(), Some("Auto-Scroll"));
        assert_eq!(autoscroll.checked(), Some(true));
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn serial_terminal_direct_typing_and_local_echo(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    let sent_rx: Rc<RefCell<Option<async_channel::Receiver<Vec<u8>>>>> =
        Rc::new(RefCell::new(None));
    let sent_rx_hook = sent_rx.clone();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("serial-terminal", cx);
        window.render_frame(cx);

        let panel = shell.read(cx).serial_terminals[0].clone();
        let editor = panel.read(cx).editor.clone();

        // Install mock serial connection hook and connect.
        panel.update(cx, |panel, cx| {
            panel.test_connect_hook = Some(Rc::new(RefCell::new(move |_board, _index, _baud| {
                let (tx, rx) = async_channel::unbounded();
                let (_event_tx, event_rx) = async_channel::unbounded();
                *sent_rx_hook.borrow_mut() = Some(rx);
                Ok((tx, event_rx))
            })));
            panel.set_selected_device_for_test(Some((Board::Au, 0)), cx);
            panel.connect_for_test(cx);
        });
        window.render_frame(cx);
        assert!(panel.read(cx).is_connected());

        // Bottom send bar is removed; users type directly in the main terminal view.
        assert!(window.try_find("serial-send-input-wrap").is_none());
        assert!(window.try_find("serial-send-button").is_none());
        assert!(window.try_find("serial-hex-send-toggle").is_none());
        assert!(window.try_find("serial-line-ending-selector").is_none());

        // With Local Echo off, typing sends bytes without modifying the terminal buffer.
        assert!(!panel.read(cx).local_echo());
        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press("a", cx);
        window.press("enter", cx);
        window.render_frame(cx);

        let rx = sent_rx.borrow().clone().unwrap();
        assert_eq!(rx.try_recv().unwrap(), b"a");
        assert_eq!(rx.try_recv().unwrap(), b"\n");
        assert_eq!(editor.read(cx).value().as_ref(), "");

        // Turn on Local Echo: typed characters and Enter are sent and echoed locally.
        window.click("serial-local-echo-toggle", cx);
        window.render_frame(cx);
        assert!(panel.read(cx).local_echo());

        window.focus(&editor.focus_handle(cx), cx);
        window.render_frame(cx);
        window.press("h", cx);
        window.press("i", cx);
        window.press("enter", cx);
        window.render_frame(cx);

        assert_eq!(rx.try_recv().unwrap(), b"h");
        assert_eq!(rx.try_recv().unwrap(), b"i");
        assert_eq!(rx.try_recv().unwrap(), b"\n");
        assert_eq!(editor.read(cx).value().as_ref(), "> hi\n");
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn serial_terminal_clear_and_export_log_buttons_work(cx: &mut TestAppContext) {
    let export_dir = TestDirectory::new();
    let export_path = export_dir.0.join("uart_capture.log");
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("serial-terminal", cx);
        window.render_frame(cx);

        let panel = shell.read(cx).serial_terminals[0].clone();
        let editor = panel.read(cx).editor.clone();
        panel.update(cx, |panel, cx| {
            panel.test_export_path = Some(export_path.clone());
            panel.feed_rx_for_test(b"OK\n", Timestamp::from_hms_millis(8, 15, 0, 5), cx);
        });
        window.render_frame(cx);

        // Switch to Hex mode before exporting so export reflects the active format.
        window.click("serial-mode-hex", cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), "4F 4B 0A");

        window.click("serial-export-button", cx);
        window.render_frame(cx);
        let written = fs::read_to_string(&export_path).expect("exported log file should exist");
        assert_eq!(written, "4F 4B 0A");
        assert!(
            panel
                .read(cx)
                .status_text()
                .contains("Exported log to uart_capture.log"),
            "unexpected status: {}",
            panel.read(cx).status_text()
        );

        // Clicking Clear empties the terminal output.
        window.click("serial-clear-button", cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), "");
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn serial_terminal_auto_disconnects_and_reconnects_around_fpga_load(cx: &mut TestAppContext) {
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
            window.click("serial-terminal", cx);
            window.render_frame(cx);

            // Board dropdown auto-populates from BoardConnections and has no Refresh item.
            window.click("serial-device-selector", cx);
            window.render_frame(cx);
            assert!(window.try_find_by_label("Refresh").is_none());
            window.click("serial-device-selector", cx);
            window.render_frame(cx);

            let panel = shell.read(cx).serial_terminals[0].clone();
            panel.update(cx, |panel, cx| {
                panel.test_connect_hook =
                    Some(Rc::new(RefCell::new(move |_board, _index, _baud| {
                        connect_count_hook.set(connect_count_hook.get() + 1);
                        if device_available_hook.get() {
                            let (tx, _rx) = async_channel::unbounded();
                            let (_event_tx, event_rx) = async_channel::unbounded();
                            Ok((tx, event_rx))
                        } else {
                            Err("device unplugged".to_owned())
                        }
                    })));
                panel.set_selected_device_for_test(Some((Board::Au, 0)), cx);
                panel.connect_for_test(cx);
            });
            window.render_frame(cx);
            assert!(panel.read(cx).auto_reconnect_on_load());
            assert_eq!(
                window.find("serial-auto-reconnect-toggle").label(),
                Some("Reconnect on load")
            );
            assert!(panel.read(cx).is_connected());
            assert_eq!(connect_count.get(), 1);
            panel
        })
        .unwrap();

    // 1. Start a mocked LoadToRam job: terminal pauses gracefully.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            let (tx, job) = JobHandle::for_test();
            load_senders.borrow_mut().push(tx);
            shell.launch_load_job(job, window, cx);
        });
        window.render_frame(cx);
        assert!(!panel.read(cx).is_connected());
        assert_eq!(panel.read(cx).status_text(), "Paused during FPGA load…");
    })
    .unwrap();

    // Complete load job: terminal automatically reconnects.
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
        assert_eq!(panel.read(cx).status_text(), "Reconnected");
        assert_eq!(connect_count.get(), 2);
    })
    .unwrap();

    // 2. Device disappears during EraseFlash load: reconnect reports clean error status.
    device_available.set(false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("erase", cx);
        window.render_frame(cx);
        assert!(!panel.read(cx).is_connected());
        assert_eq!(panel.read(cx).status_text(), "Paused during FPGA load…");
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
            panel.read(cx).status_text(),
            "Reconnect failed: device unplugged"
        );
    })
    .unwrap();

    // 3. Disabling "Reconnect on load" leaves the terminal connected during load.
    device_available.set(true);
    cx.update_window(window_handle.into(), |_, window, cx| {
        panel.update(cx, |panel, cx| panel.connect_for_test(cx));
        window.render_frame(cx);
        assert!(panel.read(cx).is_connected());

        window.click("serial-auto-reconnect-toggle", cx);
        window.render_frame(cx);
        assert!(!panel.read(cx).auto_reconnect_on_load());

        shell.update(cx, |shell, cx| {
            let (tx, job) = JobHandle::for_test();
            load_senders.borrow_mut().push(tx);
            shell.launch_load_job(job, window, cx);
        });
        window.render_frame(cx);
        assert!(panel.read(cx).is_connected());
        assert_eq!(panel.read(cx).status_text(), "Connected");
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
fn serial_terminal_toggle_buttons_keep_constant_width(cx: &mut TestAppContext) {
    let (window_handle, _shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("serial-terminal", cx);
        window.render_frame(cx);

        for id in [
            "serial-auto-reconnect-toggle",
            "serial-timestamps-toggle",
            "serial-local-echo-toggle",
            "serial-autoscroll-toggle",
        ] {
            let before = window.find(id).bounds();
            window.click(id, cx);
            window.render_frame(cx);
            let after_toggle = window.find(id).bounds();
            assert_eq!(
                before.size.width, after_toggle.size.width,
                "{id} width changed on toggle: before={:?}, after={:?}",
                before.size, after_toggle.size
            );
            assert_eq!(
                before.size.height, after_toggle.size.height,
                "{id} height changed on toggle: before={:?}, after={:?}",
                before.size, after_toggle.size
            );

            window.click(id, cx);
            window.render_frame(cx);
            let after_restore = window.find(id).bounds();
            assert_eq!(
                before.size.width, after_restore.size.width,
                "{id} width changed on restore: before={:?}, after={:?}",
                before.size, after_restore.size
            );
        }

        let ascii_before = window.find("serial-mode-ascii").bounds();
        let hex_before = window.find("serial-mode-hex").bounds();
        let hex_ascii_before = window.find("serial-mode-hex-ascii").bounds();

        window.click("serial-mode-hex", cx);
        window.render_frame(cx);

        assert_eq!(
            window.find("serial-mode-ascii").bounds().size,
            ascii_before.size,
            "serial-mode-ascii size changed when deactivated"
        );
        assert_eq!(
            window.find("serial-mode-hex").bounds().size,
            hex_before.size,
            "serial-mode-hex size changed when activated"
        );
        assert_eq!(
            window.find("serial-mode-hex-ascii").bounds().origin.x,
            hex_ascii_before.origin.x,
            "serial-mode-hex-ascii shifted horizontally when switching display mode"
        );
    })
    .unwrap();
    cx.run_until_parked();
}
