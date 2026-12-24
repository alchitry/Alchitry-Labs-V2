use std::{fs, path::PathBuf};

use alchitry_boards::Board;
use alchitry_library::list_templates;
use alchitry_project::{NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    panels::pin_planner::model::{PinFilter, PinStatus, PortRowStatus, line_number_at},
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
        let item = window.find_by_label("Pin Planner");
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
            let _ = window.find("pin-bank-Control");
            let _ = window.find("pin-bank-On-Board");
            let _ = window.find("pin-metric-conflicts");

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
