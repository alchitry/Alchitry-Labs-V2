use std::{fs, time::Duration};

use gpui_kit::{
    AppContext as _, ElementId, TestAppContext, base::Root, point, px, test::TestWindowExt as _,
};

use crate::{
    services::settings::{SettingsStore, ToolSettings},
    ui::dialog::AlchitryDialog,
    windows::component_library::ComponentLibraryWindow,
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn advance_tree_animation(cx: &mut TestAppContext, dialog_window: gpui_kit::AnyWindowHandle) {
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    cx.update_window(dialog_window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn component_library_search_filters_auto_expands_and_preserves_checked_selections(
    cx: &mut TestAppContext,
) {
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.open_component_library(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let library_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("component library dialog should open");

    // Search input should be auto-focused on open; typing immediately filters and auto-expands.
    cx.update_window(library_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("component-library-search-input").is_some());
        assert!(window.try_find("component-library-match-count").is_none());

        window.input("uart", cx);
        window.render_frame(cx);

        let match_count = window
            .find("component-library-match-count")
            .label()
            .expect("match count label should be present while filtering")
            .to_owned();
        assert!(
            match_count.starts_with("3 of "),
            "expected 3 UART matches (UART Rx, UART Tx, Debugger UART Transport), got: {match_count}"
        );
        assert!(window.try_find("component-library-search-clear").is_some());
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    // Matching categories auto-expanded so UART TX/RX and Debugger UART Transport are visible; non-matches are hidden.
    cx.update_window(library_window, |_, window, cx| {
        assert!(
            window
                .try_find("component-Interfaces/uart_tx.luc")
                .is_some()
        );
        assert!(
            window
                .try_find("component-Interfaces/uart_rx.luc")
                .is_some()
        );
        assert!(
            window
                .try_find("component-Debug/dbg_transport_uart.luc")
                .is_some()
        );
        assert!(
            window
                .try_find("component-Conditioning/reset_conditioner.luc")
                .is_none()
        );

        // Check UART TX while filtered.
        window.click(
            (
                ElementId::from("component-library-tree"),
                "tree-check-Interfaces/uart_tx.luc".to_owned(),
            ),
            cx,
        );
        window.render_frame(cx);
        assert_ne!(window.find("add-components").disabled(), Some(true));

        // Search for an unmatched query -> friendly empty state + 0 matches.
        window.click("component-library-search-clear", cx);
        window.render_frame(cx);
        assert!(window.try_find("component-library-match-count").is_none());
        // Checked selection must still be preserved after clearing search.
        assert_ne!(window.find("add-components").disabled(), Some(true));

        window.input("zzz_no_such_component", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("component-library-empty-state").label(),
            Some("No matching components")
        );
        assert!(
            window
                .find("component-library-match-count")
                .label()
                .is_some_and(|label| label.starts_with("0 of "))
        );

        // Clear via the empty-state Clear Search button, then search for Simple RAM.
        window.click("component-library-empty-clear", cx);
        window.render_frame(cx);
        assert!(window.try_find("component-library-empty-state").is_none());

        window.input("simple_ram.v", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    // Check Simple RAM too and add both components to the project.
    cx.update_window(library_window, |_, window, cx| {
        assert!(window.try_find("component-Memory/simple_ram.v").is_some());
        window.click(
            (
                ElementId::from("component-library-tree"),
                "tree-check-Memory/simple_ram.v".to_owned(),
            ),
            cx,
        );
        window.render_frame(cx);
        window.click("add-components", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        let session = shell.read(cx).shared.session.borrow();
        let session = session.as_ref().expect("project should remain open");
        let paths: Vec<String> = session
            .info
            .files
            .iter()
            .map(|file| file.path.to_string_lossy().into_owned())
            .collect();
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("Interfaces/uart_tx.luc")),
            "expected uart_tx.luc to be preserved and added, got: {paths:?}"
        );
        assert!(
            paths
                .iter()
                .any(|path| path.ends_with("Memory/simple_ram.v")),
            "expected simple_ram.v to be added, got: {paths:?}"
        );
    });
}

#[gpui_kit::test]
fn component_library_overview_tables_and_source_preview(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.open_component_library(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let library_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("component library dialog should open");

    let with_library = |cx: &mut TestAppContext, f: fn(&ComponentLibraryWindow, &gpui_kit::App)| {
        cx.update_window(library_window, |root_view, _, cx| {
            let root = root_view
                .downcast::<Root>()
                .expect("dialog window root should be Root");
            let dialog = root
                .read(cx)
                .view()
                .clone()
                .downcast::<AlchitryDialog>()
                .expect("dialog root view should be AlchitryDialog");
            let lib = dialog
                .read(cx)
                .content::<ComponentLibraryWindow>()
                .expect("dialog content should be ComponentLibraryWindow");
            f(lib.read(cx), cx);
        })
        .unwrap();
    };

    cx.update_window(library_window, |_, window, cx| {
        window.render_frame(cx);
        window.input("uart_tx", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    // Select UART TX and verify Overview tab omits instantiation section and shows '-' for test-only (~) params.
    cx.update_window(library_window, |_, window, cx| {
        window.click("component-Interfaces/uart_tx.luc", cx);
        window.render_frame(cx);

        assert_eq!(
            window.find("component-source-badge").label(),
            Some("Built-in Library")
        );
        assert!(window.try_find("component-instantiation-preview").is_none());
        assert!(window.try_find("component-copy-instantiation").is_none());
        assert!(window.try_find("component-parameters-table").is_some());
        assert!(window.try_find("component-ports-table").is_some());
        assert!(window.try_find("component-source-preview").is_none());
        assert_eq!(window.find("component-param-default-0").label(), Some("-"));
        assert_eq!(window.find("component-param-default-1").label(), Some("-"));

        // Switch to Source tab and verify syntax-highlighted read-only preview loads uart_tx.
        window.click("component-tab-source", cx);
        window.render_frame(cx);
        assert!(window.try_find("component-source-preview").is_some());
    })
    .unwrap();

    with_library(cx, |lib, cx| {
        let uart_source = lib.source_editor().read(cx).value().to_string();
        assert!(
            uart_source.contains("module uart_tx"),
            "expected source preview to contain uart_tx module, got:\n{uart_source}"
        );
    });

    // Switch to button_conditioner to verify mixed test-only (~) and real (=) defaults.
    cx.update_window(library_window, |_, window, cx| {
        window.click("component-tab-overview", cx);
        window.click("component-library-search-clear", cx);
        window.render_frame(cx);
        window.input("button_conditioner", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    cx.update_window(library_window, |_, window, cx| {
        window.click("component-Conditioning/button_conditioner.luc", cx);
        window.render_frame(cx);

        assert_eq!(window.find("component-param-default-0").label(), Some("-"));
        assert_eq!(window.find("component-param-default-1").label(), Some("20"));
        assert_eq!(window.find("component-param-default-2").label(), Some("2"));
    })
    .unwrap();

    // Switch to hdmi_decoder (long parameter constraint) and verify the parameter table scrolls horizontally.
    cx.update_window(library_window, |_, window, cx| {
        window.click("component-library-search-clear", cx);
        window.render_frame(cx);
        window.input("hdmi_decoder", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    cx.update_window(library_window, |_, window, cx| {
        window.click("component-Video/hdmi_decoder.luc", cx);
        window.render_frame(cx);
        assert_eq!(window.find("component-param-default-0").label(), Some("-"));
        assert_eq!(window.find("component-param-default-1").label(), Some("-"));
        assert_eq!(
            window.find("component-param-default-2").label(),
            Some("1125")
        );
        assert_eq!(
            window.find("component-param-default-3").label(),
            Some("2200")
        );
    })
    .unwrap();

    with_library(cx, |lib, _| {
        let params_handle = lib.params_table_scroll().scroll_handle();
        assert!(
            params_handle.max_offset().x > gpui_kit::px(0.),
            "expected hdmi_decoder parameters table to overflow horizontally, got max_offset={:?}",
            params_handle.max_offset()
        );
        params_handle.set_offset(gpui_kit::point(gpui_kit::px(-80.), gpui_kit::px(0.)));
        assert!(
            params_handle.offset().x < gpui_kit::px(0.),
            "expected parameters table horizontal scroll offset to update"
        );
    });

    // Switch to a Verilog component (simple_ram.v), verify scroll resets and source + overview work.
    cx.update_window(library_window, |_, window, cx| {
        window.click("component-tab-source", cx);
        window.click("component-library-search-clear", cx);
        window.render_frame(cx);
        window.input("simple_ram.v", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    cx.update_window(library_window, |_, window, cx| {
        window.click("component-Memory/simple_ram.v", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("component-source-preview").label(),
            Some("Source preview: Memory/simple_ram.v")
        );
    })
    .unwrap();

    with_library(cx, |lib, cx| {
        assert_eq!(
            lib.params_table_scroll().scroll_handle().offset().x,
            gpui_kit::px(0.),
            "expected horizontal table scroll to reset on component change"
        );
        let ram_source = lib.source_editor().read(cx).value().to_string();
        assert!(
            ram_source.contains("module simple_ram"),
            "expected source preview to update to simple_ram.v, got:\n{ram_source}"
        );
    });

    cx.update_window(library_window, |_, window, cx| {
        window.click("component-tab-overview", cx);
        window.render_frame(cx);
        assert_eq!(window.find("component-param-default-0").label(), Some("1"));
        assert_eq!(window.find("component-param-default-1").label(), Some("1"));
        assert!(window.try_find("component-instantiation-preview").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn component_library_tables_horizontally_scroll_long_parameter_and_port_values(
    cx: &mut TestAppContext,
) {
    let directory = TestDirectory::new();
    let user_lib = directory.0.join("user_library");
    fs::create_dir_all(user_lib.join("components/Custom")).unwrap();
    fs::write(
        user_lib.join("components/Custom/wide_table_component.luc"),
        concat!(
            "/**\n",
            "\"name\": \"Wide Table Component\",\n",
            "\"description\": \"Component with very long parameter and port expressions.\"\n",
            "**/\n",
            "module wide_table_component #(\n",
            "    TEST_ONLY_VERY_LONG_PARAM ~ 123_456_789 : TEST_ONLY_VERY_LONG_PARAM > 0 && TEST_ONLY_VERY_LONG_PARAM <= 1_000_000_000 && (TEST_ONLY_VERY_LONG_PARAM % 2 == 0),\n",
            "    DEFAULT_EXPRESSION_PARAM = $pow(2, 16) + $clog2(4096) + 1234567890\n",
            ")(\n",
            "    input clk,\n",
            "    output very_long_streaming_payload_channel_data_word[$clog2($pow(2, 16) + $clog2(4096)) + 64 + 32 + 16 + 8]\n",
            ") {\n",
            "    always { very_long_streaming_payload_channel_data_word = 0 }\n",
            "}\n",
        ),
    )
    .unwrap();
    let settings_file = directory.0.join("gui_settings.json");
    let mut store = SettingsStore::load_from(settings_file.clone());
    store
        .update(ToolSettings {
            user_library_path: Some(user_lib),
            ..Default::default()
        })
        .unwrap();

    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file);
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.open_component_library(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let library_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("component library dialog should open");

    cx.update_window(library_window, |_, window, cx| {
        window.render_frame(cx);
        window.input("wide_table_component", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    cx.update_window(library_window, |_, window, cx| {
        window.click("component-Custom/wide_table_component.luc", cx);
        window.render_frame(cx);
        assert_eq!(window.find("component-param-default-0").label(), Some("-"));
        assert_eq!(
            window.find("component-param-default-1").label(),
            Some("$pow(2, 16) + $clog2(4096) + 1234567890")
        );
    })
    .unwrap();

    cx.update_window(library_window, |root_view, _, cx| {
        let root = root_view
            .downcast::<Root>()
            .expect("dialog window root should be Root");
        let dialog = root
            .read(cx)
            .view()
            .clone()
            .downcast::<AlchitryDialog>()
            .expect("dialog root view should be AlchitryDialog");
        let lib = dialog
            .read(cx)
            .content::<ComponentLibraryWindow>()
            .expect("dialog content should be ComponentLibraryWindow");
        let lib = lib.read(cx);

        let params_handle = lib.params_table_scroll().scroll_handle();
        assert!(
            params_handle.max_offset().x > px(0.),
            "expected parameters table to overflow horizontally, got {:?}",
            params_handle.max_offset()
        );
        params_handle.set_offset(point(px(-100.), px(0.)));
        assert!(params_handle.offset().x < px(0.));

        let ports_handle = lib.ports_table_scroll().scroll_handle();
        assert!(
            ports_handle.max_offset().x > px(0.),
            "expected ports table to overflow horizontally, got {:?}",
            ports_handle.max_offset()
        );
        ports_handle.set_offset(point(px(-100.), px(0.)));
        assert!(ports_handle.offset().x < px(0.));
    })
    .unwrap();
}

#[gpui_kit::test]
fn component_library_split_resizes_component_tree_pane(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.open_component_library(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let library_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("component library dialog should open");

    let initial_width = cx
        .update_window(library_window, |root_view, window, cx| {
            window.render_frame(cx);
            let width = window
                .find("component-library-tree-pane")
                .bounds()
                .size
                .width;

            let root = root_view
                .downcast::<Root>()
                .expect("dialog window root should be Root");
            let dialog = root
                .read(cx)
                .view()
                .clone()
                .downcast::<AlchitryDialog>()
                .expect("dialog root view should be AlchitryDialog");
            let lib = dialog
                .read(cx)
                .content::<ComponentLibraryWindow>()
                .expect("dialog content should be ComponentLibraryWindow");
            let split_state = lib.read(cx).split_state().clone();
            split_state.update(cx, |state, cx| {
                state.resize_panel(0, px(420.), window, cx);
            });
            window.render_frame(cx);

            width
        })
        .unwrap();

    let resized_width = cx
        .update_window(library_window, |_, window, cx| {
            window.render_frame(cx);
            window
                .find("component-library-tree-pane")
                .bounds()
                .size
                .width
        })
        .unwrap();

    assert!(
        resized_width > initial_width + px(80.),
        "expected component tree pane width to grow after split resize: initial={initial_width:?}, resized={resized_width:?}"
    );
}
