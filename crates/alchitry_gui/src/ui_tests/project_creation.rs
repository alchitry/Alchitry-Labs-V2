use std::{fs, path::Path};

use alchitry_boards::BOARD_DISPLAY_ORDER;
use alchitry_project::{Language, NewFileKind, create_project_file};
use gpui_kit::{
    AppContext, MouseButton, TestAppContext,
    component::{
        ActiveTheme,
        dock::{DockPlacement, PanelId},
    },
    px, size,
    test::{TestEventExt, TestQueryExt, TestWindowExt},
};

use crate::services::settings::ThemeMode;

use super::support::{
    TestDirectory, open_project_for_ui_test, project, tab_group_panels, workspace,
};

#[gpui_kit::test]
fn file_creation_registers_a_first_class_tab_and_preserves_dirty_documents(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/wrapper.luc",
        NewFileKind::Lucid,
        "module unique_module () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    let (source_file, source_path, original_text) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path.clone(), window, cx)
            });
            let documents = shell.read(cx).shared.documents.borrow();
            let source = documents
                .iter()
                .find(|document| document.language == Language::Lucid && !document.read_only)
                .unwrap();
            (source.id, source.path.clone(), source.text.clone())
        })
        .unwrap();
    let dirty_text = format!("{original_text}\n// keep this unsaved edit\n");
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(source_file, window, cx);
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(source_file, dirty_text.clone())
            );
            shell.create_new_file(NewFileKind::Lucid, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let file_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new file dialog should open");
    let parent_size = cx
        .update_window(window_handle.into(), |_, window, _| window.bounds().size)
        .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    cx.update_window(file_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("title-bar").is_some());
        assert!(window.try_find("close-window").is_some());
    })
    .unwrap();
    cx.run_until_parked();
    let fitted_dialog_size = cx
        .update_window(file_dialog, |_, window, _| window.bounds().size)
        .unwrap();
    assert_ne!(fitted_dialog_size, size(px(480.), px(240.)));
    assert!(fitted_dialog_size.width >= px(360.));
    assert!(fitted_dialog_size.height >= px(240.));
    assert!(fitted_dialog_size.height < parent_size.height);
    cx.update_window(file_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-file-name-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.input("created_module", cx);
        window.click("create-project-file", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let (source_after, created_file, source_panel_id, created_panel_id) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            let project_directory = path.parent().unwrap();
            let created_path = project_directory.join("source/created_module.luc");
            assert!(created_path.exists());
            assert!(fs::read_to_string(&source_path).unwrap() == original_text);

            let (source_after, created_file) = {
                let documents = shell.read(cx).shared.documents.borrow();
                let source = documents
                    .iter()
                    .find(|document| document.path == source_path)
                    .unwrap();
                let created = documents
                    .iter()
                    .find(|document| document.path == created_path)
                    .unwrap();
                assert!(source.dirty);
                assert_eq!(source.text, dirty_text);
                assert!(!created.dirty);
                (source.id, created.id)
            };
            let source_panel_id = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == source_after)
                .map(|entry| PanelId::from(entry.panel.entity_id()))
                .unwrap();
            let created_panel_id = shell
                .read(cx)
                .editor_panels
                .iter()
                .find(|entry| entry.panel.read(cx).file == created_file)
                .map(|entry| PanelId::from(entry.panel.entity_id()))
                .unwrap();
            let group_panels = tab_group_panels(
                shell
                    .read(cx)
                    .dock_area
                    .read(cx)
                    .layout(DockPlacement::Center)
                    .unwrap()
                    .root(),
                source_panel_id,
            )
            .unwrap();
            assert_eq!(group_panels, vec![source_panel_id, created_panel_id]);
            assert_eq!(
                *shell.read(cx).shared.active_file.borrow(),
                Some(created_file)
            );
            assert!(
                window
                    .find(format!("editor-tab-{}", source_after.0))
                    .visible()
            );
            assert!(
                window
                    .find(format!("editor-tab-{}", created_file.0))
                    .visible()
            );
            window.click(format!("editor-tab-{}", source_after.0), cx);
            (
                source_after,
                created_file,
                source_panel_id,
                created_panel_id,
            )
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(source_after)
        );
        window.click(format!("editor-tab-{}", created_file.0), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(created_file)
        );
        // Dragging the second file tab onto the first rearranges tabs in the dock tab bar.
        window.render_frame(cx);
        let source_bounds = window
            .find(format!("editor-tab-{}", source_after.0))
            .bounds();
        let created_bounds = window
            .find(format!("editor-tab-{}", created_file.0))
            .bounds();
        let from = created_bounds.center();
        let to = source_bounds.center();
        window.pointer_down(from, MouseButton::Left, cx);
        window.pointer_move(
            gpui_kit::point(from.x - px(10.), from.y),
            Some(MouseButton::Left),
            cx,
        );
        window.pointer_move(to, Some(MouseButton::Left), cx);
        window.pointer_up(to, MouseButton::Left, cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let group_panels = tab_group_panels(
            shell
                .read(cx)
                .dock_area
                .read(cx)
                .layout(DockPlacement::Center)
                .unwrap()
                .root(),
            source_panel_id,
        )
        .unwrap();
        assert_eq!(group_panels, vec![created_panel_id, source_panel_id]);

        shell.update(cx, |shell, cx| {
            shell.create_new_file(NewFileKind::Lucid, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let duplicate_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("duplicate file dialog should open");
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("new-file-name-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.input("wrapper", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        window.click("create-project-file", cx);
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        assert!(window.try_find("title-bar").is_some());
    })
    .unwrap();
    cx.update(|_| {
        assert_eq!(
            fs::read_to_string(path.parent().unwrap().join("source/created_module.luc")).unwrap(),
            "module created_module () {\n}\n"
        );
    });
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.click("cancel-create-file", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn module_testbench_creation_uses_the_module_name_and_generated_template(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/unique_module.luc",
        NewFileKind::Lucid,
        "module unique_module #(WIDTH=8) (input clk, input rst_n, input in, output out) {}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
            shell.create_module_testbench("unique_module", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("module testbench dialog should open");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("create-project-file", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update(|_| {
        let testbench = path.parent().unwrap().join("tests/test_unique_module.py");
        let contents = fs::read_to_string(testbench).unwrap();
        assert!(contents.contains("@alchitry.target(\"unique_module\", WIDTH=8)"));
        assert!(contents.contains("async def test_unique_module(dut):"));
        assert!(contents.contains("io.in_.value = 0"));
    });

    // Also verify SystemVerilog testbench generation for the same module, plus blank .v testbench creation.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.create_module_sv_testbench("unique_module", window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let sv_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("SV module testbench dialog should open");
    cx.update_window(sv_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("create-project-file", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let sv_testbench = path.parent().unwrap().join("tests/unique_module_tb.sv");
        let contents = fs::read_to_string(&sv_testbench).unwrap();
        assert!(contents.contains("`timescale 1ns/1ps"));
        assert!(contents.contains("module unique_module_tb;"));
        assert!(contents.contains("unique_module #(.WIDTH(WIDTH)) dut ("));
        assert!(contents.contains("$finish;"));

        shell.update(cx, |shell, cx| {
            shell
                .create_named_project_file(
                    NewFileKind::SystemVerilogTest,
                    "manual_tb.v",
                    window,
                    cx,
                )
                .unwrap();
        });
        window.render_frame(cx);
        {
            let session = shell.read(cx).shared.session.borrow();
            let groups = session.as_ref().unwrap().file_groups();
            let testbenches = groups
                .iter()
                .find(|group| group.name == "Testbenches")
                .unwrap();
            assert!(
                testbenches
                    .files
                    .iter()
                    .any(|file| file.label == "unique_module_tb.sv"),
                "{testbenches:?}"
            );
            assert!(
                testbenches
                    .files
                    .iter()
                    .any(|file| file.label == "manual_tb.v"),
                "{testbenches:?}"
            );
        }
        window.click("application-menu", cx);
        assert!(
            window
                .try_find_by_label("New SystemVerilog Testbench")
                .is_some()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_file_dialog_rejects_invalid_lucid_module_names(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    // Register a Lucid file whose module name differs from its file name.
    create_project_file(
        &path,
        "source/wrapper.luc",
        NewFileKind::Lucid,
        "module unique_module () {\n}\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
            shell.create_new_file(NewFileKind::Lucid, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new file dialog should open");
    let mod_key = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    // Let the dialog fit itself to its content before any error is shown.
    cx.update_window(dialog, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    let fitted_size = cx
        .update_window(dialog, |_, window, _| window.bounds().size)
        .unwrap();
    // The test platform records the fitted size without resizing the viewport, so apply it.
    cx.simulate_window_resize(dialog, fitted_size);
    cx.run_until_parked();
    // Uppercase and underscore-prefixed names are not valid Lucid module names.
    for name in ["Counter", "_counter"] {
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            window.click("new-file-name-input", cx);
            window.press(&format!("{mod_key}-a"), cx);
            window.input(name, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-file-error").is_some());
            window.click("create-project-file", cx);
            window.render_frame(cx);
            assert!(window.try_find("new-file-error").is_some());
            // The dialog is sized up front to fit the error above the buttons.
            assert_eq!(window.bounds().size, fitted_size);
            let error = window.find("new-file-error").bounds();
            let create = window.find("create-project-file").bounds();
            assert!(error.bottom() <= create.top());
        })
        .unwrap();
    }
    // Editing the name clears the error.
    cx.update_window(dialog, |_, window, cx| {
        window.press(&format!("{mod_key}-a"), cx);
        window.input("valid_name", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_none());
    })
    .unwrap();
    // The module name must also be unique across the project's source files.
    cx.update_window(dialog, |_, window, cx| {
        window.press(&format!("{mod_key}-a"), cx);
        window.input("unique_module", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        window.click("create-project-file", cx);
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        window.click("cancel-create-file", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    let source_dir = path.parent().unwrap().join("source");
    assert!(!source_dir.join("Counter.luc").exists());
    assert!(!source_dir.join("_counter.luc").exists());
    assert!(!source_dir.join("unique_module.luc").exists());
}

#[gpui_kit::test]
fn project_creation_validation_and_theme_setting_is_available(cx: &mut TestAppContext) {
    let validation_workspace = TestDirectory::new();
    fs::create_dir(validation_workspace.0.join("Existing Project")).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| {
        gpui_kit::component::Theme::update(cx, |theme| theme.font_size = px(18.));
    });
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("New Project");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let project_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new project dialog should open");
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    let parent_size = cx
        .update_window(window_handle.into(), |_, window, _| window.bounds().size)
        .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("title-bar").is_some());
        assert!(window.try_find("close-window").is_some());
        assert_eq!(window.find("title-bar").bounds().size.height, px(45.));
    })
    .unwrap();
    cx.run_until_parked();
    // The test platform records `Window::resize` without relaying out the window, so replay the
    // requested size the way a real platform's resize event would.
    let requested_size = cx
        .update_window(project_dialog, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(project_dialog, requested_size);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        let fitted_size = window.viewport_size();
        // Platforms truncate fractional window sizes, so the fitted size must be whole pixels.
        assert_eq!(f32::from(fitted_size.width).fract(), 0.);
        assert_eq!(f32::from(fitted_size.height).fract(), 0.);
        assert_ne!(fitted_size, size(px(480.), px(240.)));
        assert!(fitted_size.width >= px(360.));
        assert!(fitted_size.height >= px(240.));
        assert!(fitted_size.height < parent_size.height);

        let board_positions = (0..BOARD_DISPLAY_ORDER.len())
            .map(|index| {
                let bounds = window.find(format!("new-project-board-{index}")).bounds();
                (bounds.top(), bounds.left())
            })
            .collect::<Vec<_>>();
        assert!(board_positions.windows(2).all(|pair| {
            pair[0].0 < pair[1].0 || (pair[0].0 == pair[1].0 && pair[0].1 < pair[1].1)
        }));
        // The fitted dialog is wide enough to show the boards as two rows of four.
        assert!(
            board_positions[..4]
                .iter()
                .all(|position| position.0 == board_positions[0].0)
        );
        assert!(
            board_positions[4..]
                .iter()
                .all(|position| position.0 == board_positions[4].0)
        );
        assert!(board_positions[4].0 > board_positions[0].0);

        let templates = shell.read(cx).templates.clone();
        for (board_index, board) in BOARD_DISPLAY_ORDER.into_iter().enumerate() {
            window.click(format!("new-project-board-{board_index}"), cx);
            window.render_frame(cx);
            for (template_index, template) in templates.iter().enumerate() {
                assert_eq!(
                    window
                        .try_find(format!("new-project-template-{template_index}"))
                        .is_some(),
                    template.compatible_boards.contains(&board),
                    "template filtering did not match {board} for {}",
                    template.id
                );
            }
        }
        // Changing the selected board must not change button widths and reflow the rows.
        let first_row_top = window.find("new-project-board-0").bounds().top();
        for index in 1..4 {
            assert_eq!(
                window
                    .find(format!("new-project-board-{index}"))
                    .bounds()
                    .top(),
                first_row_top
            );
        }

        let create_bounds = window.find("create-project").bounds();
        assert!(create_bounds.bottom() <= px(0.) + fitted_size.height);
        assert!(create_bounds.right() <= px(0.) + fitted_size.width);
        // The whole form must fit above the footer without scrolling: the last form row plus
        // the form's bottom padding has to end before the footer's top padding and border.
        let destination_bounds = window.find("choose-destination").bounds();
        let cancel_bounds = window.find("cancel-create").bounds();
        assert!(destination_bounds.bottom() + px(24.) <= cancel_bounds.top() - px(12.));
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.click("new-project-workspace-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        let workspace_text = validation_workspace.0.display().to_string();
        window.input(&workspace_text, cx);
        window.click("new-project-name-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        window.press("backspace", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Enter a project name.").is_some());
        assert_eq!(window.find("create-project").disabled(), Some(true));
        window.click("create-project", cx);
        window.render_frame(cx);
        assert!(window.try_find("new-project-name-error").is_some());
        assert!(window.try_find("new-project-error").is_none());
    })
    .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.click("new-project-name-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        window.input("Existing Project", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find_by_label(
                    "A folder named 'Existing Project' already exists in this workspace."
                )
                .is_some()
        );
    })
    .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.click("new-project-name-input", cx);
        window.press(&format!("{mod_key}-a"), cx);
        window.input("Sample Project", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-project-name-error").is_none());
        assert_ne!(window.find("create-project").disabled(), Some(true));
        window.click("new-project-workspace-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.press("backspace", cx);
        window.click("create-project", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find_by_label("Choose a workspace folder first.")
                .is_some()
        );
    })
    .unwrap();
    let fitted_template_height = cx
        .update_window(project_dialog, |_, window, cx| {
            window.render_frame(cx);
            let height = window
                .find("new-project-template-region")
                .bounds()
                .size
                .height;
            assert!(height >= px(140.));
            height
        })
        .unwrap();
    let taller_size = size(requested_size.width, requested_size.height + px(200.));
    cx.simulate_window_resize(project_dialog, taller_size);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        // The template list absorbs the extra height so the dialog has no empty gap.
        let template_height = window
            .find("new-project-template-region")
            .bounds()
            .size
            .height;
        assert!(
            template_height >= fitted_template_height + px(190.),
            "template list grew from {fitted_template_height:?} to only {template_height:?}"
        );
        let create_bounds = window.find("create-project").bounds();
        assert!(create_bounds.bottom() <= px(0.) + window.viewport_size().height);
    })
    .unwrap();
    // At the minimum window width the board buttons wrap instead of being clipped.
    let narrow_size = size(px(360.), taller_size.height);
    cx.simulate_window_resize(project_dialog, narrow_size);
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        let viewport_width = px(0.) + window.viewport_size().width;
        for index in 0..BOARD_DISPLAY_ORDER.len() {
            let bounds = window.find(format!("new-project-board-{index}")).bounds();
            assert!(
                bounds.left() >= px(0.) && bounds.right() <= viewport_width,
                "board {index} at {bounds:?} is clipped by a {viewport_width:?} wide window"
            );
        }
        for id in ["choose-destination", "cancel-create", "create-project"] {
            assert!(window.find(id).bounds().right() <= viewport_width);
        }
        window.click("cancel-create", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.click("application-menu", cx);
        assert!(window.try_find_by_label("Light Theme").is_none());
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let settings_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-theme", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-theme-dark").is_some());
        assert!(window.try_find("settings-theme-light").is_some());
        window.click("settings-theme-light", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        assert_eq!(cx.theme().background, gpui_kit::rgb(0xffffff).into());
        assert_eq!(
            shell.read(cx).settings_store.settings().theme,
            ThemeMode::Light
        );
    });
}

#[gpui_kit::test]
fn native_constraint_files_group_under_constraints_and_respect_board_family(
    cx: &mut TestAppContext,
) {
    use alchitry_boards::Board;
    use alchitry_library::list_templates;
    use alchitry_project::set_project_board;

    // 1. Xilinx (Artix-7) project supports XDC and rejects PCF/SDC.
    let (_au_dir, au_path) = project();
    set_project_board(&au_path, Board::Au).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, au_path.clone(), window, cx);
            assert!(
                shell
                    .create_named_project_file(NewFileKind::Pcf, "wrong", window, cx)
                    .is_err()
            );
            assert!(
                shell
                    .create_named_project_file(NewFileKind::Sdc, "wrong", window, cx)
                    .is_err()
            );
            shell
                .create_named_project_file(NewFileKind::Xdc, "custom_pins", window, cx)
                .unwrap();
        });
        window.render_frame(cx);
        {
            let session = shell.read(cx).shared.session.borrow();
            let groups = session.as_ref().unwrap().file_groups();
            let constraints = groups
                .iter()
                .find(|group| group.name == "Constraints")
                .unwrap();
            assert!(
                constraints
                    .files
                    .iter()
                    .any(|file| file.path == Path::new("constraint/custom_pins.xdc")
                        && file.label == "custom_pins.xdc"),
                "{constraints:?}"
            );
        }
        assert!(
            window
                .try_find("project-folder-group:Constraints/constraint")
                .is_none()
        );
        assert!(
            window
                .try_find("project-folder-group:Constraints/constraints")
                .is_none()
        );
        assert!(
            shell
                .read(cx)
                .project_board_incompatibility_reason(Board::Cu)
                .is_some_and(|reason| reason.contains("XDC"))
        );
        assert!(
            shell
                .read(cx)
                .project_board_incompatibility_reason(Board::AuV2T35)
                .is_none()
        );
        window.click("application-menu", cx);
        assert!(window.try_find_by_label("New XDC File").is_some());
        assert!(window.try_find_by_label("New PCF File").is_none());
        assert!(window.try_find_by_label("New SDC File").is_none());
        window.press("escape", cx);
        window.render_frame(cx);
    })
    .unwrap();

    // 2. Lattice (iCE40) project supports PCF and SDC and rejects XDC.
    let cu_dir = TestDirectory::new();
    let template = list_templates()
        .unwrap()
        .into_iter()
        .find(|template| {
            template.id.contains("Base Project") && template.compatible_boards.contains(&Board::Cu)
        })
        .unwrap();
    let cu_path = alchitry_library::create_project(
        &template.id,
        "Cu Native",
        Board::Cu,
        cu_dir.0.join("Cu Native"),
    )
    .unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, cu_path.clone(), window, cx);
            assert!(
                shell
                    .create_named_project_file(NewFileKind::Xdc, "wrong", window, cx)
                    .is_err()
            );
            shell
                .create_named_project_file(NewFileKind::Pcf, "custom_pins", window, cx)
                .unwrap();
            shell
                .create_named_project_file(NewFileKind::Sdc, "clocks", window, cx)
                .unwrap();
        });
        window.render_frame(cx);
        {
            let session = shell.read(cx).shared.session.borrow();
            let groups = session.as_ref().unwrap().file_groups();
            let constraints = groups
                .iter()
                .find(|group| group.name == "Constraints")
                .unwrap();
            assert!(
                constraints
                    .files
                    .iter()
                    .any(|file| file.path == Path::new("constraint/custom_pins.pcf")
                        && file.label == "custom_pins.pcf"),
                "{constraints:?}"
            );
            assert!(
                constraints
                    .files
                    .iter()
                    .any(|file| file.path == Path::new("constraint/clocks.sdc")
                        && file.label == "clocks.sdc"),
                "{constraints:?}"
            );
        }
        assert!(
            window
                .try_find("project-folder-group:Constraints/constraint")
                .is_none()
        );
        assert!(
            window
                .try_find("project-folder-group:Constraints/constraints")
                .is_none()
        );
        assert!(
            shell
                .read(cx)
                .project_board_incompatibility_reason(Board::Au)
                .is_some_and(|reason| reason.contains("Lattice"))
        );
        assert!(
            shell
                .read(cx)
                .project_board_incompatibility_reason(Board::CuV2)
                .is_none()
        );
        window.click("application-menu", cx);
        assert!(window.try_find_by_label("New PCF File").is_some());
        assert!(window.try_find_by_label("New SDC File").is_some());
        assert!(window.try_find_by_label("New XDC File").is_none());
    })
    .unwrap();
}
