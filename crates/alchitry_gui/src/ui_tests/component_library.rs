use std::time::Duration;

use gpui_kit::{
    AppContext as _, ElementId, TestAppContext,
    base::Root,
    test::{TestQueryExt as _, TestWindowExt as _},
};

use crate::{ui::dialog::AlchitryDialog, windows::component_library::ComponentLibraryWindow};

use super::support::{open_project_for_ui_test, project, workspace};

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
            match_count.starts_with("2 of "),
            "expected 2 UART matches, got: {match_count}"
        );
        assert!(window.try_find("component-library-search-clear").is_some());
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    // Matching category auto-expanded so UART TX/RX are directly clickable; non-matches are hidden.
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
fn component_library_source_preview_and_copy_instantiation(cx: &mut TestAppContext) {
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

    cx.update_window(library_window, |_, window, cx| {
        window.render_frame(cx);
        window.input("uart_tx", cx);
        window.render_frame(cx);
    })
    .unwrap();
    advance_tree_animation(cx, library_window);

    let expected_uart_snippet = "uart_tx my_uart_tx (#CLK_FREQ(100_000_000), #BAUD(1_000_000), .clk(clk), .rst(rst))\n// Inputs: data[8], new_data\n// Outputs: tx, busy";

    // Select UART TX and verify Overview tab + Copy Instantiation clipboard & feedback.
    cx.update_window(library_window, |_, window, cx| {
        window.click("component-Interfaces/uart_tx.luc", cx);
        window.render_frame(cx);

        assert_eq!(
            window.find("component-source-badge").label(),
            Some("Built-in Library")
        );
        assert_eq!(
            window.find("component-instantiation-preview").label(),
            Some(expected_uart_snippet)
        );
        assert!(window.try_find("component-parameters-table").is_some());
        assert!(window.try_find("component-ports-table").is_some());
        assert!(window.try_find("component-source-preview").is_none());

        window.click("component-copy-instantiation", cx);
        window.render_frame(cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(expected_uart_snippet.to_owned())
        );
        assert!(window.try_find_by_label("Copied!").is_some());
    })
    .unwrap();

    // Advance past the copy feedback timeout and verify the label resets.
    cx.executor().advance_clock(Duration::from_millis(2000));
    cx.run_until_parked();
    cx.update_window(library_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Copied!").is_none());
        assert!(window.try_find_by_label("Copy Instantiation").is_some());

        // Switch to Source tab and verify syntax-highlighted read-only preview loads uart_tx.
        window.click("component-tab-source", cx);
        window.render_frame(cx);
        assert!(window.try_find("component-source-preview").is_some());
        assert!(window.try_find("component-instantiation-preview").is_none());
    })
    .unwrap();

    // Inspect the embedded read-only EditorState directly via AlchitryDialog::content.
    let uart_source = cx
        .update_window(library_window, |root_view, _, cx| {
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
            lib.read(cx).source_editor().read(cx).value().to_string()
        })
        .unwrap();
    assert!(
        uart_source.contains("module uart_tx"),
        "expected source preview to contain uart_tx module, got:\n{uart_source}"
    );

    // Switch to a Verilog component (simple_ram.v) while on the Source tab, then copy its snippet.
    cx.update_window(library_window, |_, window, cx| {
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

    let ram_source = cx
        .update_window(library_window, |root_view, _, cx| {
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
            lib.read(cx).source_editor().read(cx).value().to_string()
        })
        .unwrap();
    assert!(
        ram_source.contains("module simple_ram"),
        "expected source preview to update to simple_ram.v, got:\n{ram_source}"
    );

    cx.update_window(library_window, |_, window, cx| {
        window.click("component-tab-overview", cx);
        window.render_frame(cx);
        window.click("component-copy-instantiation", cx);
        window.render_frame(cx);

        let copied = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .expect("clipboard should contain Verilog component Lucid snippet");
        assert!(
            copied.contains("simple_ram my_simple_ram (#WIDTH(1), #ENTRIES(1), .clk(clk))"),
            "unexpected simple_ram snippet:\n{copied}"
        );
    })
    .unwrap();
}
