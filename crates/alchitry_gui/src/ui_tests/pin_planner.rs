use std::{fs, path::PathBuf};

use alchitry_boards::Board;
use alchitry_library::list_templates;
use alchitry_project::{NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::pin_planner::{
        PinPlannerRedo, PinPlannerUndo,
        model::{PinBankKind, PinFilter, PinStatus, PortRowStatus, line_number_at},
    },
    services::project::ProjectSession,
    theme::LabsTheme,
};

use super::support::{TestDirectory, open_project_for_ui_test, workspace};

fn pin_planner_test_project() -> (TestDirectory, PathBuf, PathBuf) {
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
        .unwrap();
    let session = ProjectSession::create(
        &template,
        "Pin Planner Project",
        Board::AuV2T35,
        directory.0.join("project"),
    )
    .unwrap();
    let project_path = session.info.path.clone();
    let project_root = project_path.parent().unwrap();

    // Extend top-level ports with an unassigned output and a conflicting output.
    let top_path = project_root.join("source/alchitry_top.luc");
    fs::write(
        &top_path,
        "module alchitry_top (\n\
             input clk,\n\
             input rst_n,\n\
             output led[8],\n\
             input usb_rx,\n\
             output usb_tx,\n\
             output extra_sig,\n\
             output conflict_sig\n\
         ) {\n\
             always {\n\
                 led = 8h00;\n\
                 usb_tx = usb_rx;\n\
                 extra_sig = 1b0;\n\
                 conflict_sig = 1b0;\n\
             }\n\
         }\n",
    )
    .unwrap();

    // Add a writable project ACF file with a deliberate LED0 conflict against read-only alchitry.acf.
    let custom_acf = create_project_file(
        &project_path,
        "constraint/custom.acf",
        NewFileKind::Acf,
        "// Project pin overrides\nSTANDARD(LVCMOS33) {\n    pin conflict_sig LED0;\n}\n",
    )
    .unwrap();

    (directory, project_path, custom_acf)
}

#[gpui_kit::test]
fn pin_planner_opens_shows_conflicts_assigns_on_map_and_clears_conflict(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_dir, project_path, custom_acf_path) = pin_planner_test_project();
    let (window_handle, shell) = workspace(cx);

    let (custom_acf_id, lib_acf_id, initial_lib_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);

            let docs = shell.read(cx).shared.documents.borrow();
            let custom = docs
                .iter()
                .find(|doc| doc.path == custom_acf_path)
                .expect("custom.acf loaded");
            let lib = docs
                .iter()
                .find(|doc| doc.read_only && doc.path.to_string_lossy().contains("alchitry.acf"))
                .expect("alchitry.acf loaded");
            (custom.id, lib.id, lib.text.clone())
        })
        .unwrap();

    // Open custom.acf in an editor tab first so we also verify live EditorTabPanel synchronization.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(custom_acf_id, window, cx).unwrap();
        });
        window.render_frame(cx);
    })
    .unwrap();

    // Open the Pin Planner through the application menu.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("application-menu", cx);
        let item = window.within("popup-menu").find_by_label("Pin Planner");
        window.click(item.path().last().unwrap().clone(), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let planner = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let planners = shell.read(cx).pin_planners.clone();
            assert_eq!(planners.len(), 1, "Pin Planner tab should open");
            let planner = planners[0].clone();

            // Verify key visual regions exist in the rendered tree.
            let _ = window.find("pin-planner-region");
            let _ = window.find("pin-planner-board-preview");
            let bank_a = window.find("pin-bank-Bank_A").bounds();
            let bank_b = window.find("pin-bank-Bank_B").bounds();
            let _ = window.find("pin-metric-conflicts");

            // Control and On-Board live further down in the virtualized board map.
            assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::Control, cx)));
            window.render_frame(cx);
            window.render_frame(cx);
            let _ = window.find("pin-bank-Control");
            assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::OnBoard, cx)));
            window.render_frame(cx);
            window.render_frame(cx);
            let _ = window.find("pin-bank-On-Board");
            assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::HeaderA, cx)));
            window.render_frame(cx);
            window.render_frame(cx);

            // Verify physical dual-row layout: odd/even pins pair horizontally across center
            // pin numbers, consecutive signal rows align vertically, and GND rows separate pairs.
            assert!(
                bank_a.origin.x < bank_b.origin.x,
                "Bank A and Bank B should render side-by-side when space allows: bank_a={bank_a:?}, bank_b={bank_b:?}"
            );
            let a3 = window.find("pin-chip-A3").bounds();
            let a4 = window.find("pin-chip-A4").bounds();
            let a5 = window.find("pin-chip-A5").bounds();
            let a9 = window.find("pin-chip-A9").bounds();
            assert!(a3.origin.x < a4.origin.x, "odd pin A3 should sit left of even pin A4");
            assert!(
                (f32::from(a3.origin.y) - f32::from(a4.origin.y)).abs() < 2.0,
                "A3 and A4 should share the same physical connector row: a3={a3:?}, a4={a4:?}"
            );
            assert!(
                (f32::from(a3.origin.x) - f32::from(a5.origin.x)).abs() < 2.0
                    && a5.origin.y > a3.origin.y,
                "A5 should sit directly beneath A3 in the odd-pin column: a3={a3:?}, a5={a5:?}"
            );
            let step_a3_a5 = f32::from(a5.origin.y) - f32::from(a3.origin.y);
            let step_a5_a9 = f32::from(a9.origin.y) - f32::from(a5.origin.y);
            assert!(
                step_a5_a9 > step_a3_a5 * 1.5,
                "GND row (pins 7/8) should sit between A5 and A9: step_a3_a5={step_a3_a5}, step_a5_a9={step_a5_a9}"
            );

            let snap = planner.read(cx).snapshot();
            assert_eq!(snap.board, Some(Board::AuV2T35));
            assert_eq!(snap.conflict_pin_count, 1);
            assert_eq!(snap.unassigned_port_count, 1);
            assert_eq!(snap.unassigned_signals(), vec!["extra_sig"]);
            assert!(matches!(
                snap.find_pin("LED0").unwrap().status,
                PinStatus::Conflict(_)
            ));
            assert!(matches!(
                snap.find_pin("A3").unwrap().status,
                PinStatus::Free
            ));
            planner
        })
        .unwrap();

    // Filter to Unassigned and verify only extra_sig is visible, then click Pick on extra_sig
    // and click free pin A3 on the visual board map.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("pin-filter-unassigned", cx);
        window.render_frame(cx);
        assert_eq!(planner.read(cx).filter, PinFilter::Unassigned);

        window.click("pin-pick-map-extra_sig", cx);
        window.render_frame(cx);
        let _ = window.find("pin-planner-assign-banner");

        window.click("pin-chip-A3", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let snap = planner.read(cx).snapshot();
        assert_eq!(
            snap.unassigned_port_count, 0,
            "extra_sig should now be assigned"
        );
        match &snap.find_pin("A3").unwrap().status {
            PinStatus::Assigned(a) => assert_eq!(a.signal, "extra_sig"),
            other => panic!("expected A3 assigned to extra_sig, got {other:?}"),
        }

        // Verify DocumentStore buffer and open EditorTabPanel both updated with valid ACF syntax.
        let acf_text = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(custom_acf_id)
            .unwrap()
            .text
            .clone();
        assert!(acf_text.contains("pin extra_sig A3;"), "acf={acf_text}");
        assert!(
            acf_syntax::parse(&acf_text).errors().is_empty(),
            "updated ACF must parse cleanly: {acf_text}"
        );
        let editor_text = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == custom_acf_id)
            .expect("custom.acf editor tab open")
            .panel
            .read(cx)
            .editor
            .read(cx)
            .value()
            .to_string();
        assert_eq!(editor_text, acf_text);
    })
    .unwrap();

    // Now filter to Conflicts, pick conflict_sig, and click free pin A4 on the board map
    // to resolve the conflict on LED0.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("pin-filter-conflicts", cx);
        window.render_frame(cx);
        assert_eq!(planner.read(cx).filter, PinFilter::Conflicts);

        window.click("pin-pick-map-conflict_sig", cx);
        window.render_frame(cx);
        window.click("pin-chip-A4", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let snap = planner.read(cx).snapshot();
        assert_eq!(
            snap.conflict_pin_count, 0,
            "conflict on LED0 should be cleared after reassigning conflict_sig"
        );
        match &snap.find_pin("LED0").unwrap().status {
            PinStatus::Assigned(a) => {
                assert_eq!(a.signal, "led[0]");
                assert!(a.read_only);
            }
            other => panic!("expected LED0 cleanly assigned to led[0], got {other:?}"),
        }
        match &snap.find_pin("A4").unwrap().status {
            PinStatus::Assigned(a) => assert_eq!(a.signal, "conflict_sig"),
            other => panic!("expected A4 assigned to conflict_sig, got {other:?}"),
        }

        // Read-only library alchitry.acf must remain completely untouched.
        let lib_text = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(lib_acf_id)
            .unwrap()
            .text
            .clone();
        assert_eq!(lib_text, initial_lib_text);
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_jumps_to_acf_line_and_unassigns_writable_pin(cx: &mut TestAppContext) {
    let (_dir, project_path, custom_acf_path) = pin_planner_test_project();
    let (window_handle, shell) = workspace(cx);

    let (planner, custom_acf_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);
            let custom_id = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == custom_acf_path)
                .unwrap()
                .id;
            (planner, custom_id)
        })
        .unwrap();

    // Jump from conflict_sig row directly to its line in custom.acf.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("pin-filter-conflicts", cx);
        window.render_frame(cx);
        window.click("pin-jump-acf-conflict_sig", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let editor_entry = shell
            .read(cx)
            .editor_panels
            .iter()
            .find(|entry| entry.panel.read(cx).file == custom_acf_id)
            .expect("jumping from Pin Planner should open custom.acf");
        let editor = editor_entry.panel.read(cx).editor.read(cx);
        let selected_offset = editor.selected_range().start;
        let text = editor.value().to_string();
        assert_eq!(
            line_number_at(&text, selected_offset),
            3,
            "cursor should land on line 3 (`pin conflict_sig LED0;`)"
        );
    })
    .unwrap();

    // Switch back to Pin Planner, unassign conflict_sig, and verify custom.acf updates cleanly.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_pin_planner(window, cx);
        });
        window.render_frame(cx);
        window.click("pin-unassign-conflict_sig", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let snap = planner.read(cx).snapshot();
        assert_eq!(snap.conflict_pin_count, 0);
        let row = snap
            .port_rows
            .iter()
            .find(|row| row.signal == "conflict_sig")
            .unwrap();
        assert_eq!(row.status, PortRowStatus::Unassigned);
        let acf_text = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(custom_acf_id)
            .unwrap()
            .text
            .clone();
        assert!(!acf_text.contains("conflict_sig"));
        assert!(acf_syntax::parse(&acf_text).errors().is_empty());

        // Also exercise light theme rendering to verify full dark & light theme compatibility.
        LabsTheme::light().apply(cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_handles_many_active_pins_with_virtualization_caching_and_readable_sizing(
    cx: &mut TestAppContext,
) {
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
        .unwrap();
    let session = ProjectSession::create(
        &template,
        "Heavy Pin Planner Project",
        Board::AuV2T35,
        directory.0.join("project"),
    )
    .unwrap();
    let project_path = session.info.path.clone();
    let project_root = project_path.parent().unwrap();

    // Build a top module and writable ACF activating 140+ pins across Bank A, Bank B,
    // Control, and DDR3 to exercise the heavy active-pin path.
    let converter = Board::AuV2T35.converters()[0];
    let mut target_pins: Vec<&str> = converter
        .pins
        .iter()
        .map(|p| p.name)
        .filter(|name| {
            !name.starts_with("DDR_")
                && !matches!(
                    *name,
                    "CLOCK"
                        | "RESET"
                        | "USB_RX"
                        | "USB_TX"
                        | "LED0"
                        | "LED1"
                        | "LED2"
                        | "LED3"
                        | "LED4"
                        | "LED5"
                        | "LED6"
                        | "LED7"
                )
        })
        .take(136)
        .collect();
    // Explicitly include DDR3 pins so we exercise 140+ total active pins and verify that
    // DDR3 is always shown in the virtualized board map without a Show/Hide toggle.
    target_pins.extend(
        converter
            .pins
            .iter()
            .map(|p| p.name)
            .filter(|name| name.starts_with("DDR_"))
            .take(20),
    );
    let bus_width = target_pins.len() + 10;

    let top_path = project_root.join("source/alchitry_top.luc");
    fs::write(
        &top_path,
        format!(
            "module alchitry_top (\n\
                 input clk,\n\
                 input rst_n,\n\
                 output led[8],\n\
                 input usb_rx,\n\
                 output usb_tx,\n\
                 output wide_bus[{bus_width}]\n\
             ) {{\n\
                 always {{\n\
                     led = 8h00;\n\
                     usb_tx = usb_rx;\n\
                     wide_bus = {bus_width}b0;\n\
                 }}\n\
             }}\n"
        ),
    )
    .unwrap();

    let mut acf_content = String::from("// Heavy pin map\nSTANDARD(LVCMOS33) {\n");
    for (idx, pin_name) in target_pins.iter().enumerate() {
        acf_content.push_str(&format!("    pin wide_bus[{idx}] {pin_name};\n"));
    }
    acf_content.push_str("}\n");
    create_project_file(
        &project_path,
        "constraint/heavy.acf",
        NewFileKind::Acf,
        &acf_content,
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let planner = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);

            let snap1 = planner.read(cx).snapshot();
            let snap2 = planner.read(cx).snapshot();
            assert_eq!(
                snap1.version, snap2.version,
                "repeated snapshot() calls without state changes must hit the cache"
            );
            assert!(
                snap1.assigned_pin_count >= 140,
                "expected at least 140 active pins, got {}",
                snap1.assigned_pin_count
            );

            // Verify upgraded readable pill dimensions (no tiny 21px pills) and rem-based scaling.
            let a3 = window.find("pin-chip-A3").bounds();
            assert!(
                f32::from(a3.size.height) >= 24.0 && f32::from(a3.size.width) >= 105.0,
                "connector pin pills should be comfortably sized for >= text_xs typography: a3={a3:?}"
            );

            // Verify right-pane port table is virtualized: with 160+ port rows, only visible rows
            // should be mounted in the rendered tree.
            let rendered_row_count = snap1
                .port_rows
                .iter()
                .filter(|row| window.try_find(row.row_id.clone()).is_some())
                .count();
            assert!(
                rendered_row_count > 0 && rendered_row_count < 40,
                "port table should virtualize {} rows instead of mounting all of them (mounted={rendered_row_count})",
                snap1.port_rows.len()
            );

            // Verify left-pane board map is also virtualized: out of all assignable pins across
            // Bank A, Bank B, Control, On-Board, USB, and DDR3, only the visible slice is mounted.
            let total_pin_chips: usize = snap1.banks.iter().map(|b| b.pins.len()).sum();
            let rendered_pin_chips: usize = snap1
                .banks
                .iter()
                .flat_map(|b| b.pins.iter())
                .filter(|pin| window.try_find(pin.chip_id.clone()).is_some())
                .count();
            assert!(
                rendered_pin_chips > 0 && rendered_pin_chips < total_pin_chips / 2,
                "board map should virtualize {total_pin_chips} pin chips instead of mounting all of them (mounted={rendered_pin_chips})"
            );

            // Exercise filter switching and pin selection across banks without losing snapshot cache.
            for filter in [
                PinFilter::Assigned,
                PinFilter::Unassigned,
                PinFilter::All,
            ] {
                planner.update(cx, |panel, cx| panel.set_filter(filter, cx));
                window.render_frame(cx);
            }
            assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::HeaderA, cx)));
            window.render_frame(cx);
            window.render_frame(cx);
            for pin_name in ["A3", "A4", "B3"] {
                window.click(format!("pin-chip-{pin_name}"), cx);
                window.render_frame(cx);
                assert_eq!(planner.read(cx).selected_pin.as_deref(), Some(pin_name));
            }
            assert_eq!(
                planner.read(cx).snapshot().version,
                snap1.version,
                "filtering and pin selection must reuse cached snapshot"
            );

            // Non-port analysis events bump hierarchy_revision without changing top_ports_revision;
            // the pin planner snapshot cache must remain valid across those updates.
            let hierarchy_rev = shell.read(cx).shared.hierarchy_revision.get();
            shell
                .read(cx)
                .shared
                .hierarchy_revision
                .set(hierarchy_rev.wrapping_add(1));
            assert_eq!(
                planner.read(cx).snapshot().version,
                snap1.version,
                "unrelated hierarchy_revision bumps must reuse cached snapshot"
            );

            // Verify rem-based connector pill sizing grows cleanly when UI scale increases.
            let mut scaled_theme = LabsTheme::dark();
            scaled_theme.ui_scale = 1.25;
            scaled_theme.apply(cx);
            window.render_frame(cx);
            assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::HeaderA, cx)));
            window.render_frame(cx);
            window.render_frame(cx);
            let a3_scaled = window.find("pin-chip-A3").bounds();
            assert!(
                a3_scaled.size.height > a3.size.height && a3_scaled.size.width > a3.size.width,
                "pin pills should scale proportionally with UI scale: base={a3:?}, scaled={a3_scaled:?}"
            );
            LabsTheme::dark().apply(cx);
            window.render_frame(cx);

            planner
        })
        .unwrap();

    // Verify DDR3 is always shown (no Show/Hide DDR3 toggle button) and reachable by scrolling.
    cx.update_window(window_handle.into(), |_, window, cx| {
        let snap = planner.read(cx).snapshot();
        let ddr_bank = snap
            .banks
            .iter()
            .find(|b| b.kind == PinBankKind::Ddr3)
            .expect("AuV2T35 should include a DDR3 bank");
        assert!(
            ddr_bank.assigned_count > 0,
            "test setup must assign DDR3 pins so DDR3 content is exercised"
        );
        assert!(
            planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::Ddr3, cx)),
            "should be able to scroll virtualized board map to DDR3 bank"
        );
        window.render_frame(cx);
        window.render_frame(cx);
        let _ = window.find("pin-bank-ddr3");
        assert!(
            window.try_find("pin-planner-toggle-ddr").is_none(),
            "Show/Hide DDR3 toggle button should be removed"
        );
        let first_ddr_chip = ddr_bank.pins[0].chip_id.clone();
        let ddr_chip_bounds = window
            .try_find(first_ddr_chip)
            .expect("DDR3 pins should always be visible when scrolled into view")
            .bounds();
        let rem_px = f32::from(window.rem_size());
        assert!(
            f32::from(ddr_chip_bounds.size.height) >= 3.7 * rem_px - 0.5,
            "peripheral pin chips must leave enough vertical clearance for both pin label and sub-label without clipping: chip={ddr_chip_bounds:?}, rem={rem_px}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_control_moves_inline_when_wide_and_undo_redo_works(cx: &mut TestAppContext) {
    let (_directory, project_path, custom_acf_path) = pin_planner_test_project();
    // Open wide enough that the flexible left pane has space for Bank A, Bank B,
    // and Control inline side-by-side (3 columns).
    let (window_handle, shell) = super::support::workspace_at_width(cx, 1800.0);

    let (planner, custom_acf_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);
            window.render_frame(cx);
            window.render_frame(cx);

            let bank_a = window.find("pin-bank-Bank_A").bounds();
            let bank_b = window.find("pin-bank-Bank_B").bounds();
            let control = window.find("pin-bank-Control").bounds();
            assert!(
                bank_a.origin.x < bank_b.origin.x && bank_b.origin.x < control.origin.x,
                "Control bank should move inline to the right of Bank A and Bank B when wide: a={bank_a:?}, b={bank_b:?}, control={control:?}"
            );
            assert!(
                (f32::from(bank_a.origin.y) - f32::from(control.origin.y)).abs() < 2.0,
                "Control bank should align on the same row as Bank A and Bank B when wide: a={bank_a:?}, control={control:?}"
            );

            let custom_acf_id = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == custom_acf_path)
                .expect("custom.acf should be loaded")
                .id;
            (planner, custom_acf_id)
        })
        .unwrap();

    // Open custom.acf in an editor tab too, then focus back to Pin Planner so we verify
    // Undo/Redo keeps both Pin Planner and open ACF editor tabs synchronized.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file_at_offset(custom_acf_id, 0, window, cx);
            let _ = shell.open_pin_planner(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    // Initially nothing to undo or redo.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(!planner.read(cx).can_undo());
        assert!(!planner.read(cx).can_redo());
        // Assign extra_sig -> A3 via Pick + board map click.
        window.click("pin-filter-unassigned", cx);
        window.render_frame(cx);
        window.click("pin-pick-map-extra_sig", cx);
        window.render_frame(cx);
        assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::HeaderA, cx)));
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("pin-chip-A3", cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let snap = planner.read(cx).snapshot();
        assert!(matches!(
            snap.find_pin("A3").unwrap().status,
            PinStatus::Assigned(ref a) if a.signal == "extra_sig"
        ));
        assert!(planner.read(cx).can_undo());
        assert!(!planner.read(cx).can_redo());

        // Trigger Undo via the PinPlannerUndo action (dispatched on the focused PinPlannerPanel).
        window.dispatch_action(Box::new(PinPlannerUndo), cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let snap = planner.read(cx).snapshot();
        assert!(
            matches!(snap.find_pin("A3").unwrap().status, PinStatus::Free),
            "Undo should revert extra_sig assignment on A3"
        );
        assert!(!planner.read(cx).can_undo());
        assert!(planner.read(cx).can_redo());

        let acf_text = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(custom_acf_id)
            .unwrap()
            .text
            .clone();
        assert!(
            !acf_text.contains("pin extra_sig A3"),
            "Undo should revert custom.acf text:\n{acf_text}"
        );

        // Trigger Redo via header Redo button.
        window.click("pin-planner-redo", cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let snap = planner.read(cx).snapshot();
        assert!(
            matches!(
                snap.find_pin("A3").unwrap().status,
                PinStatus::Assigned(ref a) if a.signal == "extra_sig"
            ),
            "Redo should reapply extra_sig assignment on A3"
        );
        assert!(planner.read(cx).can_undo());
        assert!(!planner.read(cx).can_redo());

        // Now unassign conflict_sig, undo it, and redo it via keyboard actions.
        window.click("pin-filter-conflicts", cx);
        window.render_frame(cx);
        window.click("pin-unassign-conflict_sig", cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let snap = planner.read(cx).snapshot();
        assert_eq!(snap.conflict_pin_count, 0);

        window.dispatch_action(Box::new(PinPlannerUndo), cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let snap = planner.read(cx).snapshot();
        assert_eq!(
            snap.conflict_pin_count, 1,
            "Undo should restore unassigned conflict_sig mapping"
        );

        window.dispatch_action(Box::new(PinPlannerRedo), cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, _window, cx| {
        let snap = planner.read(cx).snapshot();
        assert_eq!(
            snap.conflict_pin_count, 0,
            "Redo should re-apply unassigning conflict_sig"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_undo_respects_search_focus_external_edits_and_narrow_preview_bounds(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path, custom_acf_path) = pin_planner_test_project();
    // Narrow window (~1100px total with 260px sidebar + 480px right pane -> ~360px left pane)
    // forces BoardPreview into stacked layout and connectors into 1-column layout.
    let (window_handle, shell) = super::support::workspace_at_width(cx, 1100.0);

    let (planner, custom_acf_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);
            window.render_frame(cx);
            window.render_frame(cx);

            // BoardPreview content (down through the bottom status legend row) must fit inside
            // its virtualized card bounds with zero vertical clipping even at narrow width.
            let preview_bounds = window.find("pin-planner-board-preview").bounds();
            let status_bounds = window.find("pin-planner-board-preview-status").bounds();
            assert!(
                status_bounds.bottom() <= preview_bounds.bottom() + gpui_kit::px(1.0),
                "stacked BoardPreview must not clip its bottom status legend: preview={preview_bounds:?}, status={status_bounds:?}"
            );

            // Also verify 1.25x UI scale does not clip the stacked BoardPreview card.
            let mut scaled_theme = LabsTheme::dark();
            scaled_theme.ui_scale = 1.25;
            scaled_theme.apply(cx);
            window.render_frame(cx);
            window.render_frame(cx);
            let preview_scaled = window.find("pin-planner-board-preview").bounds();
            let status_scaled = window.find("pin-planner-board-preview-status").bounds();
            assert!(
                status_scaled.bottom() <= preview_scaled.bottom() + gpui_kit::px(1.0),
                "scaled stacked BoardPreview must not clip its bottom status legend: preview={preview_scaled:?}, status={status_scaled:?}"
            );
            LabsTheme::dark().apply(cx);
            window.render_frame(cx);

            let custom_acf_id = shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.path == custom_acf_path)
                .expect("custom.acf should be loaded")
                .id;
            (planner, custom_acf_id)
        })
        .unwrap();

    // Unassign conflict_sig so the Pin Planner undo stack has a recorded entry.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("pin-filter-conflicts", cx);
        window.render_frame(cx);
        window.click("pin-unassign-conflict_sig", cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    // Focus the search box and dispatch InputUndo + PinPlannerUndo: neither may steal focus
    // from search_input or undo the Pin Planner ACF mutation.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(planner.read(cx).snapshot().conflict_pin_count, 0);
        assert!(planner.read(cx).can_undo());

        window
            .within("pin-planner-right-pane")
            .click("input-state", cx);
        window.render_frame(cx);
        assert!(
            planner.read(cx).is_search_focused(window, cx),
            "clicking search input should focus search_input"
        );
        window.dispatch_action(Box::new(gpui_kit::base::input::Undo), cx);
        window.dispatch_action(Box::new(PinPlannerUndo), cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(
            planner.read(cx).is_search_focused(window, cx),
            "Undo while search box is focused must not steal focus from search_input"
        );
        assert_eq!(
            planner.read(cx).snapshot().conflict_pin_count,
            0,
            "Undo while search box is focused must not mutate ACF pin assignments"
        );
        assert!(
            planner.read(cx).can_undo(),
            "Pin Planner undo entry must remain intact when search box handled/blocked undo"
        );
    })
    .unwrap();

    // Simulate a manual external edit to custom.acf and verify Pin Planner undo refuses to
    // overwrite the external edit.
    let external_text = "// manual user edit\npin clk CLOCK;\n".to_owned();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            assert!(shell.apply_acf_document_edit(
                custom_acf_id,
                external_text.clone(),
                "External edit".to_owned(),
                window,
                cx,
            ));
        });
        window.render_frame(cx);

        // Return focus to Pin Planner and trigger Undo.
        window.click("pin-planner-board-preview", cx);
        window.render_frame(cx);
        assert!(
            !planner.read(cx).is_search_focused(window, cx),
            "clicking pin-planner-board-preview should blur search_input"
        );
        assert!(
            gpui_kit::Focusable::focus_handle(&planner, cx).is_focused(window),
            "clicking pin-planner-board-preview should focus PinPlannerPanel"
        );
        window.dispatch_action(Box::new(PinPlannerUndo), cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);

        let acf_text = shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .get(custom_acf_id)
            .unwrap()
            .text
            .clone();
        assert_eq!(
            acf_text, external_text,
            "Pin Planner undo must not overwrite manual edits made outside Pin Planner"
        );
        assert!(
            !planner.read(cx).can_undo(),
            "stale undo entry for externally modified file should be cleared"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_initial_width_caps_left_pane_medium_widgets_and_double_click_assign_unassign(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path, _custom_acf_path) = pin_planner_test_project();
    // Ultra-wide window (2400px -> ~2140px pin-planner-region): left pane must cap at the
    // 3-bank width (~981px at 1.0x) while the right pane fills all remaining horizontal space.
    let (window_handle, shell) = super::support::workspace_at_width(cx, 2400.0);

    let planner = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);
            window.render_frame(cx);
            window.render_frame(cx);
            window.render_frame(cx);

            let map_bounds = window.find("pin-planner-map-pane").bounds();
            let right_bounds = window.find("pin-planner-right-pane").bounds();
            assert!(
                f32::from(map_bounds.size.width) <= 1010.0,
                "left board map pane should cap at the 3-bank width on open: map={map_bounds:?}, right={right_bounds:?}"
            );
            assert!(
                f32::from(right_bounds.size.width) >= 1000.0,
                "right pane should fill remaining horizontal space on wide windows: map={map_bounds:?}, right={right_bounds:?}"
            );

            // All 3 V2 banks (Bank A, Bank B, Control) should fit inline inside the capped left pane.
            let bank_a = window.find("pin-bank-Bank_A").bounds();
            let bank_b = window.find("pin-bank-Bank_B").bounds();
            let control = window.find("pin-bank-Control").bounds();
            assert!(
                bank_a.origin.x < bank_b.origin.x && bank_b.origin.x < control.origin.x,
                "Bank A, Bank B, and Control should all sit inline: a={bank_a:?}, b={bank_b:?}, control={control:?}"
            );

            // Medium widgets: Undo button and filter slider should render at medium height (>= 28px).
            let undo_bounds = window.find("pin-planner-undo").bounds();
            let slider_bounds = window.find("pin-filter-slider").bounds();
            assert!(
                f32::from(undo_bounds.size.height) >= 28.0,
                "Undo button should be medium-sized: {undo_bounds:?}"
            );
            assert!(
                f32::from(slider_bounds.size.height) >= 28.0,
                "Filter slider should use medium multi_slider: {slider_bounds:?}"
            );

            planner
        })
        .unwrap();

    // Scroll Bank A into view and double-click free pin A3 -> assign dropdown opens on the pin.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert!(planner.update(cx, |p, cx| p.scroll_map_to_bank(PinBankKind::HeaderA, cx)));
        window.render_frame(cx);
        window.render_frame(cx);

        let a3_bounds = window.find("pin-chip-A3").bounds();
        super::support::double_click(window, "pin-chip-A3", cx);
        window.render_frame(cx);
        window.render_frame(cx);

        let menu_bounds = window.find("pin-planner-pin-assign-menu").bounds();
        assert!(
            (f32::from(menu_bounds.origin.x) - f32::from(a3_bounds.center().x)).abs() < 40.0
                && (f32::from(menu_bounds.origin.y) - f32::from(a3_bounds.center().y)).abs()
                    < 40.0,
            "assign dropdown should open directly on the double-clicked pin: pin={a3_bounds:?}, menu={menu_bounds:?}"
        );

        let item_bounds = window
            .find_all_by_label("extra_sig")
            .into_iter()
            .find(|el| {
                el.path()
                    .iter()
                    .any(|seg| *seg == gpui_kit::ElementId::Name("popup-menu".into()))
            })
            .expect("expected popup-menu item for unassigned signal extra_sig")
            .bounds();
        gpui_kit::test::TestEventExt::pointer_down(
            window,
            item_bounds.center(),
            gpui_kit::MouseButton::Left,
            cx,
        );
        gpui_kit::test::TestEventExt::pointer_up(
            window,
            item_bounds.center(),
            gpui_kit::MouseButton::Left,
            cx,
        );
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    // Verify A3 is now assigned to extra_sig, menu closed, and no last-action banner exists.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let snap = planner.read(cx).snapshot();
        assert!(
            matches!(
                snap.find_pin("A3").unwrap().status,
                PinStatus::Assigned(ref a) if a.signal == "extra_sig"
            ),
            "selecting extra_sig from pin double-click dropdown should assign A3"
        );
        assert!(
            window.try_find("pin-planner-pin-assign-menu").is_none(),
            "assign dropdown should dismiss after selecting a signal"
        );
        assert!(
            window.try_find("pin-planner-status-notice").is_none(),
            "last-action status notice banner should be removed"
        );
        assert!(
            window.try_find("pin-planner-dismiss-notice").is_none(),
            "dismiss notice button should be removed"
        );

        // Double-click assigned pin A3 -> should unassign it directly.
        super::support::double_click(window, "pin-chip-A3", cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let snap = planner.read(cx).snapshot();
        assert!(
            matches!(snap.find_pin("A3").unwrap().status, PinStatus::Free),
            "double-clicking an assigned writable pin should unassign it"
        );
        assert!(
            window.try_find("pin-planner-pin-assign-menu").is_none(),
            "unassigning via double-click should not open the assign menu"
        );
        assert!(
            window.try_find("pin-planner-status-notice").is_none(),
            "last-action status notice banner must not reappear after unassign"
        );
        assert!(
            planner.read(cx).can_undo(),
            "double-click unassign should record an undo entry"
        );

        // Opening the assign menu on A3 and clicking outside dismisses it cleanly.
        super::support::double_click(window, "pin-chip-A3", cx);
        window.render_frame(cx);
        assert!(window.try_find("pin-planner-pin-assign-menu").is_some());
        window.click("pin-planner-board-badge", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("pin-planner-pin-assign-menu").is_none(),
            "clicking outside should dismiss the pin assign menu"
        );

        // Scroll directly to LED0 (Control bank): double-clicking conflict pin LED0 (1 writable
        // entry + 1 read-only library entry) unassigns the writable entry; double-clicking
        // read-only LED1 keeps it assigned and reports the read-only reason to workspace status.
        assert!(planner.update(cx, |p, cx| p.scroll_map_to_pin("LED0", cx)));
        window.render_frame(cx);
        window.render_frame(cx);
        super::support::double_click(window, "pin-chip-LED0", cx);
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let snap = planner.read(cx).snapshot();
        assert_eq!(
            snap.conflict_pin_count, 0,
            "double-clicking a conflict pin with a single writable entry should unassign that entry"
        );
        assert!(
            matches!(
                snap.find_pin("LED0").unwrap().status,
                PinStatus::Assigned(ref a) if a.read_only
            ),
            "read-only library assignment on LED0 must remain intact"
        );

        // Double-click read-only LED1: must remain assigned and report error in workspace status.
        super::support::double_click(window, "pin-chip-LED1", cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let snap_after = planner.read(cx).snapshot();
        assert!(
            matches!(
                snap_after.find_pin("LED1").unwrap().status,
                PinStatus::Assigned(ref a) if a.read_only
            ),
            "double-clicking a read-only library pin must not unassign it"
        );
        assert!(
            shell
                .read(cx)
                .shared
                .status
                .borrow()
                .contains("read-only library"),
            "double-clicking a read-only library pin should report status in the workspace status bar"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_right_pane_medium_actions_fit_without_clipping_at_1400px_and_scaled(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path, _custom_acf_path) = pin_planner_test_project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        let _planner = shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.open_pin_planner(window, cx)
        });
        window.render_frame(cx);
        window.render_frame(cx);
        window.render_frame(cx);

        // Assigned filter in the test project contains only read-only library constraints
        // (Jump-to-ACF icon only), so the Actions column should stay compact without blank bloat.
        window.click("pin-filter-assigned", cx);
        window.render_frame(cx);
        let readonly_actions_bounds = window.find("pin-planner-table-header-actions").bounds();

        // Vertical scrollbar host must start strictly below the table header so it never
        // overlaps the right-aligned "Actions" column header.
        let header_bounds = window.find("pin-planner-table-header").bounds();
        let v_scrollbar_host = window.find("pin-planner-table-v-scrollbar-host").bounds();
        assert!(
            v_scrollbar_host.top() >= header_bounds.bottom() - gpui_kit::px(1.0),
            "vertical scrollbar must start below table header: header={header_bounds:?}, v_scrollbar={v_scrollbar_host:?}"
        );

        // Verify Unassigned filter actions (Pick / Pick… + Assign dropdown) fit within table
        // content without overflowing the right edge at 1.0x scale.
        window.click("pin-filter-unassigned", cx);
        window.render_frame(cx);
        let unassigned_content_1x = window.find("pin-planner-table-content").bounds();
        let assign_dropdown_1x = window.find("pin-dropdown-extra_sig").bounds();
        assert!(
            assign_dropdown_1x.right() <= unassigned_content_1x.right() + gpui_kit::px(1.0),
            "Unassigned Assign dropdown must fit within table content at 1.0x: content={unassigned_content_1x:?}, assign={assign_dropdown_1x:?}"
        );
        window.click("pin-pick-map-extra_sig", cx);
        window.render_frame(cx);
        let assign_dropdown_picking_1x = window.find("pin-dropdown-extra_sig").bounds();
        assert!(
            assign_dropdown_picking_1x.right() <= unassigned_content_1x.right() + gpui_kit::px(1.0),
            "Unassigned Assign dropdown must fit while Pick… is active at 1.0x: content={unassigned_content_1x:?}, assign={assign_dropdown_picking_1x:?}"
        );
        window.click("pin-pick-map-extra_sig", cx);
        window.render_frame(cx);

        // Switch to Conflicts so conflict_sig (writable assigned row: Pick, Jump-to-ACF, Unassign)
        // is visible at row 0.
        window.click("pin-filter-conflicts", cx);
        window.render_frame(cx);

        let writable_actions_bounds = window.find("pin-planner-table-header-actions").bounds();
        assert!(
            readonly_actions_bounds.size.width < writable_actions_bounds.size.width,
            "read-only Actions column should shrink tightly compared to writable Actions: readonly={readonly_actions_bounds:?}, writable={writable_actions_bounds:?}"
        );
        assert!(
            readonly_actions_bounds.size.width <= gpui_kit::px(90.0),
            "read-only Actions column must not reserve large blank space: {readonly_actions_bounds:?}"
        );
        assert!(
            writable_actions_bounds.size.width <= gpui_kit::px(170.0),
            "writable Actions column should stay compact without redundant Assign dropdown: {writable_actions_bounds:?}"
        );

        let right_bounds = window.find("pin-planner-right-pane").bounds();
        let conflicts_tab_bounds = window.find("pin-filter-conflicts").bounds();
        let unassign_bounds = window.find("pin-unassign-conflict_sig").bounds();
        assert!(
            conflicts_tab_bounds.right() <= right_bounds.right() + gpui_kit::px(1.0),
            "medium filter slider must fit within right pane at 1400px: right={right_bounds:?}, conflicts_tab={conflicts_tab_bounds:?}"
        );
        assert!(
            unassign_bounds.right() <= right_bounds.right() + gpui_kit::px(1.0),
            "rightmost medium row action button must not clip at 1400px: right={right_bounds:?}, unassign={unassign_bounds:?}"
        );

        // Activate Pick mode ("Pick…") and verify the row still does not clip.
        window.click("pin-pick-map-conflict_sig", cx);
        window.render_frame(cx);
        let unassign_picking = window.find("pin-unassign-conflict_sig").bounds();
        assert!(
            unassign_picking.right() <= right_bounds.right() + gpui_kit::px(1.0),
            "rightmost medium row action button must not clip while Pick is active: right={right_bounds:?}, unassign={unassign_picking:?}"
        );

        // At 1.25x UI scale inside the preserved split width, the table gracefully overflows
        // and scrolls horizontally (header and rows moving in lockstep) so Actions stay reachable.
        let mut scaled_theme = LabsTheme::dark();
        scaled_theme.ui_scale = 1.25;
        scaled_theme.apply(cx);
        window.render_frame(cx);
        window.render_frame(cx);
        let header_scaled = window.find("pin-planner-table-header").bounds();
        let v_scrollbar_scaled = window.find("pin-planner-table-v-scrollbar-host").bounds();
        assert!(
            v_scrollbar_scaled.top() >= header_scaled.bottom() - gpui_kit::px(1.0),
            "vertical scrollbar must remain below table header at 1.25x scale: header={header_scaled:?}, v_scrollbar={v_scrollbar_scaled:?}"
        );
        let table_section_scaled = window.find("pin-planner-table-section").bounds();
        let table_content_scaled = window.find("pin-planner-table-content").bounds();
        let header_actions_before = window.find("pin-planner-table-header-actions").bounds();
        let unassign_before = window.find("pin-unassign-conflict_sig").bounds();
        assert!(
            table_content_scaled.size.width > table_section_scaled.size.width,
            "table content should overflow viewport width at 1.25x scale so columns stay readable: section={table_section_scaled:?}, content={table_content_scaled:?}"
        );
        assert!(
            unassign_before.right() <= table_content_scaled.right() + gpui_kit::px(1.0),
            "action buttons must fit within scrollable table content width: content={table_content_scaled:?}, unassign={unassign_before:?}"
        );

        let scroll_pos = table_section_scaled.center();
        for _ in 0..8 {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: scroll_pos,
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(-6.0, 0.0)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);
        }

        let header_actions_after = window.find("pin-planner-table-header-actions").bounds();
        let unassign_after = window.find("pin-unassign-conflict_sig").bounds();
        let header_shift = f32::from(header_actions_before.origin.x - header_actions_after.origin.x);
        let row_shift = f32::from(unassign_before.origin.x - unassign_after.origin.x);
        assert!(
            row_shift > 10.0,
            "horizontal scroll must move overflowing signal table rows left into view: before={unassign_before:?}, after={unassign_after:?}"
        );
        assert!(
            (header_shift - row_shift).abs() <= 1.5,
            "table header and rows must scroll horizontally in lockstep: header_shift={header_shift}, row_shift={row_shift}"
        );
        assert!(
            unassign_after.right() <= table_section_scaled.right() + gpui_kit::px(2.0),
            "scrolling horizontally to the end must bring rightmost action button into view: section={table_section_scaled:?}, unassign={unassign_after:?}"
        );

        // Also check Unassigned (Pick… + Assign dropdown) fits within table content at 1.25x.
        window.click("pin-filter-unassigned", cx);
        window.render_frame(cx);
        window.click("pin-pick-map-extra_sig", cx);
        window.render_frame(cx);
        let unassigned_content_scaled = window.find("pin-planner-table-content").bounds();
        let assign_dropdown_scaled = window.find("pin-dropdown-extra_sig").bounds();
        assert!(
            assign_dropdown_scaled.right() <= unassigned_content_scaled.right() + gpui_kit::px(1.0),
            "Unassigned Assign dropdown must fit within scrollable table content at 1.25x while Pick… is active: content={unassigned_content_scaled:?}, assign={assign_dropdown_scaled:?}"
        );

        LabsTheme::dark().apply(cx);
        window.render_frame(cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_toolbar_button_launches_pin_planner(cx: &mut TestAppContext) {
    let (_directory, project_path, _custom_acf_path) = pin_planner_test_project();
    let (window_handle, shell) = workspace(cx);

    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);

        assert!(
            window.try_find("pin-planner-region").is_none(),
            "Pin Planner should not be open before clicking the toolbar button"
        );
        let component_bounds = window.find("component-library").bounds();
        let pin_planner_btn_bounds = window.find("pin-planner").bounds();
        assert!(
            pin_planner_btn_bounds.left() >= component_bounds.right() - gpui_kit::px(1.0),
            "Pin Planner toolbar button should sit to the right of Component Library: component={component_bounds:?}, pin_planner={pin_planner_btn_bounds:?}"
        );

        window.click("pin-planner", cx);
        window.render_frame(cx);
        window.render_frame(cx);

        assert!(
            window.try_find("pin-planner-region").is_some(),
            "clicking the Pin Planner toolbar button must open Pin Planner"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_status_tags_trigger_horizontal_scroll_without_clipping(cx: &mut TestAppContext) {
    let (_directory, project_path, custom_acf_path) = pin_planner_test_project();
    // Give extra_sig multiple attribute tags so the Status / ACF tag row exceeds the
    // default right-pane width and must widen scrollable table content instead of clipping.
    fs::write(
        &custom_acf_path,
        "// Project pin overrides\n\
         STANDARD(LVCMOS33) {\n\
             PULLDOWN {\n\
                 FREQUENCY(100MHz) {\n\
                     SLEW(FAST) {\n\
                         pin extra_sig A3;\n\
                     }\n\
                 }\n\
             }\n\
         }\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        let _planner = shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            shell.open_pin_planner(window, cx)
        });
        window.render_frame(cx);
        window.render_frame(cx);
        window.render_frame(cx);

        // Filter to extra_sig so the multi-tagged row sits at row 0 of the virtualized list.
        window
            .within("pin-planner-right-pane")
            .click("input-state", cx);
        window.input("extra_sig", cx);
        window.render_frame(cx);
        window.render_frame(cx);

        let table_section = window.find("pin-planner-table-section").bounds();
        let table_content = window.find("pin-planner-table-content").bounds();
        let unassign_before = window.find("pin-unassign-extra_sig").bounds();

        assert!(
            table_content.size.width > table_section.size.width,
            "Status / ACF tags should widen scrollable table content past the right pane so tags scroll instead of clipping: section={table_section:?}, content={table_content:?}"
        );
        assert!(
            unassign_before.right() <= table_content.right() + gpui_kit::px(1.0),
            "tags and actions must fit cleanly inside scrollable table content width: content={table_content:?}, unassign={unassign_before:?}"
        );

        let scroll_pos = table_section.center();
        for _ in 0..10 {
            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: scroll_pos,
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(-6.0, 0.0)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);
        }

        let unassign_after = window.find("pin-unassign-extra_sig").bounds();
        assert!(
            unassign_after.origin.x < unassign_before.origin.x - gpui_kit::px(10.0),
            "horizontal scroll must move tagged Status / ACF rows into view: before={unassign_before:?}, after={unassign_after:?}"
        );
        assert!(
            unassign_after.right() <= table_section.right() + gpui_kit::px(2.0),
            "scrolling horizontally to the end must reveal all tags and rightmost action button: section={table_section:?}, unassign={unassign_after:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_create_custom_acf_opens_new_file_instead_of_alchitry_acf(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
        .unwrap();
    let session = ProjectSession::create(
        &template,
        "Create Custom ACF Project",
        Board::AuV2T35,
        directory.0.join("project"),
    )
    .unwrap();
    let project_path = session.info.path.clone();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
            // Open read-only alchitry.acf first so active_file points to it before opening Pin Planner.
            let lib_acf_id = shell
                .shared
                .documents
                .borrow()
                .iter()
                .find(|doc| doc.read_only && doc.path.to_string_lossy().contains("alchitry.acf"))
                .expect("read-only alchitry.acf should exist in base project")
                .id;
            shell.open_file(lib_acf_id, window, cx);
            shell.open_pin_planner(window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);

        // Click "Create custom.acf" in the Pin Planner header.
        window.click("pin-planner-create-acf", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let active_path = shell.read(cx).shared.active_file.borrow().and_then(|id| {
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .get(id)
                .map(|doc| doc.path.clone())
        });
        let active_path =
            active_path.expect("an editor file should be active after creating custom.acf");
        assert!(
            active_path.ends_with("constraint/custom.acf"),
            "Create custom.acf must jump to the newly created constraint/custom.acf, not alchitry.acf: got {active_path:?}"
        );
        let focused_editor_path = shell.read(cx).editor_panels.iter().find_map(|entry| {
            let panel = entry.panel.read(cx);
            gpui_kit::Focusable::focus_handle(&panel.editor, cx)
                .contains_focused(window, cx)
                .then(|| {
                    shell
                        .read(cx)
                        .shared
                        .documents
                        .borrow()
                        .get(panel.file)
                        .map(|doc| doc.path.clone())
                })
                .flatten()
        });
        assert!(
            focused_editor_path
                .as_ref()
                .is_some_and(|path| path.ends_with("constraint/custom.acf")),
            "focused editor tab must be the newly created custom.acf: got {focused_editor_path:?}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_auto_create_custom_acf_on_assign_keeps_planner_focused_and_undo_working(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let directory = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| template.id == "Lucid/Base Project/Base Project.alp")
        .unwrap();
    let session = ProjectSession::create(
        &template,
        "Auto Create ACF Focus Project",
        Board::AuV2T35,
        directory.0.join("project"),
    )
    .unwrap();
    let project_path = session.info.path.clone();
    let project_root = project_path.parent().unwrap();
    fs::write(
        project_root.join("source/alchitry_top.luc"),
        "module alchitry_top (\n\
             input clk,\n\
             input rst_n,\n\
             output led[8],\n\
             input usb_rx,\n\
             output usb_tx,\n\
             output extra_sig\n\
         ) {\n\
             always {\n\
                 led = 8h00;\n\
                 usb_tx = usb_rx;\n\
                 extra_sig = 1b0;\n\
             }\n\
         }\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let planner = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let lib_acf_id = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| {
                        doc.read_only && doc.path.to_string_lossy().contains("alchitry.acf")
                    })
                    .expect("read-only alchitry.acf should exist in base project")
                    .id;
                shell.open_file(lib_acf_id, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);
            window.render_frame(cx);

            // Pick extra_sig and assign it to free pin A3 (auto-creating constraint/custom.acf).
            window.click("pin-filter-unassigned", cx);
            window.render_frame(cx);
            window.click("pin-pick-map-extra_sig", cx);
            window.render_frame(cx);
            assert!(planner.update(cx, |p, cx| p.scroll_map_to_pin("A3", cx)));
            window.render_frame(cx);
            window.render_frame(cx);
            window.click("pin-chip-A3", cx);
            window.render_frame(cx);
            planner
        })
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("pin-planner-region").is_some(),
            "Pin Planner must remain active after auto-creating custom.acf during assignment"
        );
        assert!(
            gpui_kit::Focusable::focus_handle(&planner, cx).is_focused(window),
            "Pin Planner must retain keyboard focus after auto-creating custom.acf so Undo/Redo keep working"
        );
        assert!(
            matches!(
                planner.read(cx).snapshot().find_pin("A3").map(|p| &p.status),
                Some(PinStatus::Assigned(a)) if a.signal.as_ref() == "extra_sig"
            ),
            "extra_sig should be assigned to A3 in newly created custom.acf"
        );

        // Keyboard Undo should immediately undo the assignment without needing to refocus Pin Planner.
        window.dispatch_action(Box::new(PinPlannerUndo), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            matches!(
                planner
                    .read(cx)
                    .snapshot()
                    .find_pin("A3")
                    .map(|p| &p.status),
                Some(PinStatus::Free)
            ),
            "PinPlannerUndo should immediately revert the assignment on A3"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn pin_planner_target_acf_dropdown_selects_target_file_for_assignments(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_directory, project_path, custom_acf_path) = pin_planner_test_project();
    let second_acf_path = create_project_file(
        &project_path,
        "constraint/io_pins.acf",
        NewFileKind::Acf,
        "// Secondary writable constraints\n",
    )
    .unwrap();

    let (window_handle, shell) = workspace(cx);
    let (custom_acf_id, second_acf_id, planner) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let planner = shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                shell.open_pin_planner(window, cx)
            });
            window.render_frame(cx);
            window.render_frame(cx);
            let docs = shell.read(cx).shared.documents.borrow();
            let custom_id = docs
                .iter()
                .find(|doc| doc.path == custom_acf_path)
                .expect("custom.acf loaded")
                .id;
            let second_id = docs
                .iter()
                .find(|doc| doc.path == second_acf_path)
                .expect("io_pins.acf loaded")
                .id;
            (custom_id, second_id, planner)
        })
        .unwrap();

    // Open Target dropdown, confirm read-only alchitry.acf is shown, and switch target to io_pins.acf.
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            window.find("pin-planner-target-acf").label(),
            Some("Target: constraint/custom.acf")
        );
        window.click("pin-planner-target-acf", cx);
        window.render_frame(cx);

        let _ = window
            .within("popup-menu")
            .find_by_label("alchitry.acf (Read-only)");
        let second_item = window
            .within("popup-menu")
            .find_by_label("constraint/io_pins.acf");
        window.click(second_item.path().last().unwrap().clone(), cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Assign unassigned port extra_sig to A3 and verify it lands in io_pins.acf, not custom.acf.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            window.find("pin-planner-target-acf").label(),
            Some("Target: constraint/io_pins.acf")
        );
        window.click("pin-filter-unassigned", cx);
        window.render_frame(cx);
        window.click("pin-pick-map-extra_sig", cx);
        window.render_frame(cx);
        assert!(planner.update(cx, |p, cx| p.scroll_map_to_pin("A3", cx)));
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("pin-chip-A3", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Reassigning an already-assigned writable signal (conflict_sig in custom.acf) must update
    // custom.acf in place rather than duplicating it into io_pins.acf.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("pin-filter-conflicts", cx);
        window.render_frame(cx);
        window.click("pin-pick-map-conflict_sig", cx);
        window.render_frame(cx);
        assert!(planner.update(cx, |p, cx| p.scroll_map_to_pin("A4", cx)));
        window.render_frame(cx);
        window.render_frame(cx);
        window.click("pin-chip-A4", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let docs = shell.read(cx).shared.documents.borrow();
        let custom_text = docs.get(custom_acf_id).unwrap().text.clone();
        let second_text = docs.get(second_acf_id).unwrap().text.clone();
        assert!(
            !custom_text.contains("extra_sig"),
            "custom.acf must not receive new assignments when io_pins.acf is selected:\n{custom_text}"
        );
        assert!(
            custom_text.contains("pin conflict_sig A4;"),
            "existing writable assignment conflict_sig should update in place in custom.acf:\n{custom_text}"
        );
        assert!(
            second_text.contains("pin extra_sig A3;"),
            "selected target io_pins.acf must receive the new pin assignment:\n{second_text}"
        );
        assert!(
            !second_text.contains("conflict_sig"),
            "reassigning conflict_sig must not duplicate it into io_pins.acf:\n{second_text}"
        );
    })
    .unwrap();

    // Switching to another project with identically named ACF files must not leak the previous
    // project's selected target (io_pins.acf) into the new project.
    let (_other_dir, other_project_path, _) = pin_planner_test_project();
    let _other_second_acf = create_project_file(
        &other_project_path,
        "constraint/io_pins.acf",
        NewFileKind::Acf,
        "// Other project secondary constraints\n",
    )
    .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, other_project_path, window, cx);
            shell.open_pin_planner(window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("pin-planner-target-acf").label(),
            Some("Target: constraint/custom.acf"),
            "switching projects must reset target ACF to the new project's primary writable file"
        );
    })
    .unwrap();
}
