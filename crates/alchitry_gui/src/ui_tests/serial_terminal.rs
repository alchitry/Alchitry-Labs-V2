use std::time::Duration;

use gpui_kit::{AppContext, EntityInputHandler, Focusable, TestAppContext, test::TestWindowExt};

use crate::{
    panels::serial_terminal::ClearSerialTerminal,
    services::settings::{SavedPane, SavedTab},
};

use super::support::workspace;

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn settle_serial_device_scan(cx: &mut TestAppContext) {
    // `SerialTerminalPanel::new` probes USB devices on a background OS thread and
    // delivers the result through `async_channel`. Wait briefly so the probe finishes
    // cleanly before the test's `TestAppContext` drops.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn serial_terminal_opens_from_toolbar_focuses_singleton_and_persists_in_layout(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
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
    settle_serial_device_scan(cx);
}

#[gpui_kit::test]
fn serial_terminal_connect_without_board_stays_disconnected(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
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
    settle_serial_device_scan(cx);
}

#[gpui_kit::test]
fn serial_terminal_search_bar_is_find_only_and_clear_action_clears_output(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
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
        let replace_shortcut = if cfg!(target_os = "macos") {
            "cmd-shift-f"
        } else {
            "ctrl-h"
        };
        window.press(replace_shortcut, cx);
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
    settle_serial_device_scan(cx);
}
