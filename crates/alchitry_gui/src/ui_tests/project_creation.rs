use std::{fs, path::Path};

use alchitry_boards::{BOARD_DISPLAY_ORDER, Board};
use alchitry_library::{TemplateLanguage, list_templates};
use alchitry_project::{
    ImportFileCategory, Language, NewFileKind, create_project_file, set_project_board,
};
use gpui_kit::{
    AnyWindowHandle, AppContext, Entity, Pixels, Size, TestAppContext, WindowHandle,
    base::Root,
    component::dock::{DockPlacement, PanelId},
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::workspace::WorkspaceShell;

use super::support::{
    TestDirectory, fast_click, fast_input, fast_press, open_project_for_ui_test, project,
    tab_group_panels, workspace,
};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn fit_dialog_window(cx: &mut TestAppContext, dialog: AnyWindowHandle) -> Size<Pixels> {
    cx.update_window(dialog, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
    // The test platform records `Window::resize` without relaying out the window, so replay the
    // requested size the way a real platform's resize event would.
    let fitted_size = cx
        .update_window(dialog, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(dialog, fitted_size);
    cx.run_until_parked();
    fitted_size
}

fn open_fitted_new_project_dialog(
    cx: &mut TestAppContext,
) -> (
    WindowHandle<Root>,
    Entity<WorkspaceShell>,
    AnyWindowHandle,
    Size<Pixels>,
) {
    let (window_handle, shell) = workspace(cx);
    cx.update(|cx| {
        gpui_kit::component::Theme::update(cx, |theme| theme.font_size = px(18.));
    });
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "application-menu", cx);
        let item = window.find_by_label("New Project");
        fast_click(window, item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let project_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new project dialog should open");
    let requested_size = fit_dialog_window(cx, project_dialog);
    (window_handle, shell, project_dialog, requested_size)
}

#[gpui_kit::test]
fn new_file_dialog_creates_file_opens_tab_and_preserves_dirty_buffers(cx: &mut TestAppContext) {
    let (_directory, path) = project();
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
    cx.simulate_window_resize(file_dialog, fitted_dialog_size);
    cx.run_until_parked();

    cx.update_window(file_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "new-file-name-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "created_module", cx);
        fast_click(window, "create-project-file", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        let project_directory = path.parent().unwrap();
        let created_path = project_directory.join("source/created_module.luc");
        assert!(created_path.exists());
        assert_eq!(
            fs::read_to_string(&created_path).unwrap(),
            "module created_module () {\n}\n"
        );
        assert_eq!(fs::read_to_string(&source_path).unwrap(), original_text);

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
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_file_dialog_rejects_duplicate_file_name_without_closing(cx: &mut TestAppContext) {
    let (_directory, path) = project();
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

    let duplicate_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("duplicate file dialog should open");
    fit_dialog_window(cx, duplicate_dialog);
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "new-file-name-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "wrapper", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(duplicate_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        fast_click(window, "create-project-file", cx);
        assert!(window.try_find("new-file-error").is_some());
        assert!(window.try_find("title-bar").is_some());
        fast_click(window, "cancel-create-file", cx);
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
        fast_click(window, "create-project-file", cx);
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
        fast_click(window, "create-project-file", cx);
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
        fast_click(window, "application-menu", cx);
        assert!(
            window
                .try_find_by_label("New SystemVerilog Testbench")
                .is_some()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_lucid_file_dialog_supports_module_hls_module_and_hls_pipeline_templates(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
        });
    })
    .unwrap();

    for (button_id, file_name, expected_contents) in [
        (
            "new-lucid-template-hls-module",
            "my_hls_mod",
            "hls module my_hls_mod () {\n}\n",
        ),
        (
            "new-lucid-template-hls-pipeline",
            "my_hls_pipe",
            "hls pipeline my_hls_pipe () {\n}\n",
        ),
    ] {
        cx.update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.create_new_file(NewFileKind::Lucid, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();

        let dialog = cx
            .update(|cx| shell.read(cx).dialog_window)
            .expect("new lucid file dialog should open");
        fit_dialog_window(cx, dialog);
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-lucid-template-selector").is_some());
            fast_click(window, button_id, cx);
            fast_click(window, "new-file-name-input", cx);
            fast_press(window, &mod_key("a"), cx);
            fast_input(window, file_name, cx);
            fast_click(window, "create-project-file", cx);
        })
        .unwrap();
        cx.run_until_parked();

        let created_path = path
            .parent()
            .unwrap()
            .join(format!("source/{file_name}.luc"));
        assert_eq!(
            fs::read_to_string(&created_path).unwrap(),
            expected_contents
        );
    }

    // Non-Lucid file dialogs should not show the Lucid template selector.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.create_new_file(NewFileKind::SystemVerilog, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let sv_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new sv file dialog should open");
    fit_dialog_window(cx, sv_dialog);
    cx.update_window(sv_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-lucid-template-selector").is_none());
        assert!(window.try_find("new-sv-template-selector").is_some());
        fast_click(window, "cancel-create-file", cx);
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_file_dialog_supports_sv_templates_headers_and_duplicate_module_validation(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    create_project_file(
        &path,
        "source/existing_sv.sv",
        NewFileKind::SystemVerilog,
        "module taken_sv_mod (input logic clk); endmodule\n",
    )
    .unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let source_dir = path.parent().unwrap().join("source");

    // Verify all 4 SV templates (Module, Package, Interface, Header -> .svh).
    let cases = [
        (
            "new-sv-template-module",
            "sv_mod",
            "sv_mod.sv",
            "module sv_mod (\n    input  logic clk,\n    input  logic rst\n);\n\nendmodule\n",
        ),
        (
            "new-sv-template-package",
            "bus_pkg",
            "bus_pkg.sv",
            "package bus_pkg;\n\nendpackage\n",
        ),
        (
            "new-sv-template-interface",
            "bus_if",
            "bus_if.sv",
            "interface bus_if;\n\nendinterface\n",
        ),
        (
            "new-sv-template-header",
            "common_defs",
            "common_defs.svh",
            "`ifndef COMMON_DEFS_SVH\n`define COMMON_DEFS_SVH\n\n`endif // COMMON_DEFS_SVH\n",
        ),
    ];

    for (option_id, name, expected_file, expected_contents) in cases {
        cx.update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.create_new_file(NewFileKind::SystemVerilog, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let dialog = cx
            .update(|cx| shell.read(cx).dialog_window)
            .expect("new sv dialog should open");
        fit_dialog_window(cx, dialog);
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            fast_click(window, option_id, cx);
            fast_click(window, "new-file-name-input", cx);
            fast_press(window, &mod_key("a"), cx);
            fast_input(window, name, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-file-error").is_none());
            fast_click(window, "create-project-file", cx);
        })
        .unwrap();
        cx.run_until_parked();
        let created = source_dir.join(expected_file);
        assert!(
            created.is_file(),
            "expected {} to be created",
            created.display()
        );
        assert_eq!(fs::read_to_string(&created).unwrap(), expected_contents);
    }

    // Duplicate SV module names are rejected in Module mode, but allowed for Header mode.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.create_new_file(NewFileKind::SystemVerilog, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();
    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("new sv dialog should open");
    fit_dialog_window(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "new-file-name-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "taken_sv_mod", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        // Switching to Header (.svh) clears the duplicate-module error.
        fast_click(window, "new-sv-template-header", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_none());
        fast_click(window, "cancel-create-file", cx);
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
    // Let the dialog fit itself to its content before any error is shown.
    let fitted_size = fit_dialog_window(cx, dialog);
    // Uppercase and underscore-prefixed names are not valid Lucid module names.
    for name in ["Counter", "_counter"] {
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            fast_click(window, "new-file-name-input", cx);
            fast_press(window, &mod_key("a"), cx);
            fast_input(window, name, cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(dialog, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("new-file-error").is_some());
            fast_click(window, "create-project-file", cx);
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
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "valid_name", cx);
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
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "unique_module", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-file-error").is_some());
        fast_click(window, "create-project-file", cx);
        assert!(window.try_find("new-file-error").is_some());
        fast_click(window, "cancel-create-file", cx);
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
fn new_project_dialog_fits_content_and_filters_templates_by_board(cx: &mut TestAppContext) {
    let (window_handle, shell, project_dialog, _requested_size) =
        open_fitted_new_project_dialog(cx);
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
        assert!(window.try_find("new-project-language-selector").is_some());
        for (lang_button, expected_lang) in [
            ("new-project-language-lucid", TemplateLanguage::Lucid),
            ("new-project-language-sv", TemplateLanguage::SystemVerilog),
        ] {
            fast_click(window, lang_button, cx);
            for (board_index, board) in BOARD_DISPLAY_ORDER.into_iter().enumerate() {
                fast_click(window, format!("new-project-board-{board_index}"), cx);
                for (template_index, template) in templates.iter().enumerate() {
                    assert_eq!(
                        window
                            .try_find(format!("new-project-template-{template_index}"))
                            .is_some(),
                        template.language == expected_lang
                            && template.compatible_boards.contains(&board),
                        "template filtering did not match ({expected_lang}, {board}) for {}",
                        template.id
                    );
                }
            }
        }
        fast_click(window, "new-project-language-lucid", cx);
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
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_project_dialog_validates_name_conflicts_and_workspace_path(cx: &mut TestAppContext) {
    let validation_workspace = TestDirectory::new();
    fs::create_dir(validation_workspace.0.join("Existing Project")).unwrap();
    let (_window_handle, _shell, project_dialog, _requested_size) =
        open_fitted_new_project_dialog(cx);

    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "new-project-workspace-input", cx);
        fast_press(window, &mod_key("a"), cx);
        let workspace_text = validation_workspace.0.display().to_string();
        fast_input(window, &workspace_text, cx);
        fast_click(window, "new-project-name-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_press(window, "backspace", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Enter a project name.").is_some());
        assert_eq!(window.find("create-project").disabled(), Some(true));
        fast_click(window, "create-project", cx);
        assert!(window.try_find("new-project-name-error").is_some());
        assert!(window.try_find("new-project-error").is_none());
    })
    .unwrap();
    cx.update_window(project_dialog, |_, window, cx| {
        fast_click(window, "new-project-name-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "Existing Project", cx);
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
        fast_click(window, "new-project-name-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_input(window, "Sample Project", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(project_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("new-project-name-error").is_none());
        assert_ne!(window.find("create-project").disabled(), Some(true));
        fast_click(window, "new-project-workspace-input", cx);
        fast_press(window, &mod_key("a"), cx);
        fast_press(window, "backspace", cx);
        fast_click(window, "create-project", cx);
        assert!(
            window
                .try_find_by_label("Choose a workspace folder first.")
                .is_some()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn new_project_dialog_resizes_template_list_and_wraps_boards_when_narrow(cx: &mut TestAppContext) {
    let (_window_handle, shell, project_dialog, requested_size) =
        open_fitted_new_project_dialog(cx);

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

    // At the 500px minimum dialog width, both 4-board rows fit without clipping.
    let min_dialog_size = size(px(500.), taller_size.height);
    cx.simulate_window_resize(project_dialog, min_dialog_size);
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
    })
    .unwrap();

    // At narrower widths the board sliders reflow to 2 per row instead of clipping.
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
        fast_click(window, "cancel-create", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
}

#[gpui_kit::test]
fn artix7_project_supports_xdc_constraints_and_blocks_ice40_boards(cx: &mut TestAppContext) {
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
        fast_click(window, "application-menu", cx);
        assert!(window.try_find_by_label("New XDC File").is_some());
        assert!(window.try_find_by_label("New PCF File").is_none());
        assert!(window.try_find_by_label("New SDC File").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn ice40_project_supports_pcf_and_sdc_constraints_and_blocks_artix7_boards(
    cx: &mut TestAppContext,
) {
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
    let (window_handle, shell) = workspace(cx);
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
        fast_click(window, "application-menu", cx);
        assert!(window.try_find_by_label("New PCF File").is_some());
        assert!(window.try_find_by_label("New SDC File").is_some());
        assert!(window.try_find_by_label("New XDC File").is_none());
        assert!(window.try_find_by_label("Import Files").is_some());
    })
    .unwrap();
}

#[gpui_kit::test]
fn import_existing_source_and_constraint_files_copies_registers_and_preserves_dirty_buffers(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    let external = TestDirectory::new();
    let ext_luc = external.0.join("imported_mod.luc");
    let ext_sv = external.0.join("uart_rx.sv");
    let ext_acf = external.0.join("extra_pins.acf");
    fs::write(&ext_luc, "module imported_mod () {\n}\n").unwrap();
    fs::write(&ext_sv, "module uart_rx;\nendmodule\n").unwrap();
    fs::write(&ext_acf, "// imported constraints\n").unwrap();

    // Also place an untracked file inside source/ to verify in-place registration.
    let project_root = path.parent().unwrap();
    let in_place = project_root.join("source/untracked_local.luc");
    fs::write(&in_place, "module untracked_local () {\n}\n").unwrap();

    let (window_handle, shell) = workspace(cx);
    let (top_file, top_path, original_top) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path.clone(), window, cx);
            });
            let documents = shell.read(cx).shared.documents.borrow();
            let top = documents
                .iter()
                .find(|doc| doc.language == Language::Lucid && !doc.read_only)
                .unwrap();
            (top.id, top.path.clone(), top.text.clone())
        })
        .unwrap();

    let dirty_top = format!("{original_top}\n// unsaved edit preserved across import\n");
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(top_file, window, cx);
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_file, dirty_top.clone())
            );
            shell.import_files_from_paths(
                vec![
                    ext_luc.clone(),
                    ext_sv.clone(),
                    ext_acf.clone(),
                    in_place.clone(),
                ],
                None,
                window,
                cx,
            );
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(project_root.join("source/imported_mod.luc").is_file());
        assert!(project_root.join("source/uart_rx.sv").is_file());
        assert!(project_root.join("constraint/extra_pins.acf").is_file());
        assert!(in_place.is_file());

        let documents = shell.read(cx).shared.documents.borrow();
        let top_after = documents.iter().find(|doc| doc.path == top_path).unwrap();
        assert!(top_after.dirty);
        assert_eq!(top_after.text, dirty_top);

        let imported_doc = documents
            .iter()
            .find(|doc| doc.path.ends_with("imported_mod.luc"))
            .unwrap();
        assert_eq!(
            *shell.read(cx).shared.active_file.borrow(),
            Some(imported_doc.id)
        );
        assert!(documents.iter().any(|doc| doc.path.ends_with("uart_rx.sv")));
        assert!(
            documents
                .iter()
                .any(|doc| doc.path.ends_with("extra_pins.acf"))
        );
        assert!(
            documents
                .iter()
                .any(|doc| doc.path.ends_with("untracked_local.luc"))
        );
        assert_eq!(
            shell.read(cx).shared.status.borrow().as_str(),
            "Imported 4 files"
        );
        assert!(
            window
                .find(format!("editor-tab-{}", imported_doc.id.0))
                .visible()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn import_conflict_prompts_and_replace_overwrites_file_and_clears_its_dirty_overlay(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    let existing_helper = create_project_file(
        &path,
        "source/helper.luc",
        NewFileKind::Lucid,
        "module helper () {\n    // original\n}\n",
    )
    .unwrap();
    let external = TestDirectory::new();
    let replacement = external.0.join("helper.luc");
    let replacement_text = "module helper () {\n    // replaced from import\n}\n";
    fs::write(&replacement, replacement_text).unwrap();

    let (window_handle, shell) = workspace(cx);
    let (top_file, top_path, helper_file, original_top) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, path.clone(), window, cx);
            });
            let documents = shell.read(cx).shared.documents.borrow();
            let top = documents
                .iter()
                .find(|doc| doc.path.ends_with("alchitry_top.luc"))
                .unwrap();
            let helper = documents
                .iter()
                .find(|doc| doc.path == existing_helper)
                .unwrap();
            (top.id, top.path.clone(), helper.id, top.text.clone())
        })
        .unwrap();

    let dirty_top = format!("{original_top}\n// keep top dirty\n");
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_file(top_file, window, cx);
            shell.open_file(helper_file, window, cx);
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_file, dirty_top.clone())
            );
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(helper_file, "// unsaved edit to be replaced\n".to_owned())
            );
            shell.import_files_from_paths(
                vec![replacement.clone()],
                Some(ImportFileCategory::Source),
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();

    // First, cancel the conflict confirmation and verify nothing changed.
    let cancel_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("conflict confirmation dialog should open");
    cx.update_window(cancel_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    assert_eq!(
        fs::read_to_string(&existing_helper).unwrap(),
        "module helper () {\n    // original\n}\n"
    );

    // Retry and click Replace; the disk file and open editor update while top stays dirty.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.import_files_from_paths(
                vec![replacement.clone()],
                Some(ImportFileCategory::Source),
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();

    let replace_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("replace confirmation dialog should open");
    cx.update_window(replace_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, _, cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(
            fs::read_to_string(&existing_helper).unwrap(),
            replacement_text
        );
        let documents = shell.read(cx).shared.documents.borrow();
        let top_after = documents.iter().find(|doc| doc.path == top_path).unwrap();
        assert!(top_after.dirty);
        assert_eq!(top_after.text, dirty_top);

        let helper_after = documents
            .iter()
            .find(|doc| doc.path == existing_helper)
            .unwrap();
        assert!(!helper_after.dirty);
        assert_eq!(helper_after.text, replacement_text);
    })
    .unwrap();
}

#[gpui_kit::test]
fn import_rejects_unsupported_or_incompatible_files_and_reports_skipped_items(
    cx: &mut TestAppContext,
) {
    let (_directory, path) = project();
    set_project_board(&path, Board::Cu).unwrap();
    let external = TestDirectory::new();
    let bad_xdc = external.0.join("xilinx.xdc");
    let bad_txt = external.0.join("notes.txt");
    let good_pcf = external.0.join("pins.pcf");
    fs::write(&bad_xdc, "# xdc\n").unwrap();
    fs::write(&bad_txt, "hello\n").unwrap();
    fs::write(&good_pcf, "set_io clk P7\n").unwrap();

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            // Without an open project, importing sets status cleanly.
            shell.begin_import_files(None, window, cx);
            assert_eq!(
                shell.shared.status.borrow().as_str(),
                "Open a project before importing files."
            );

            open_project_for_ui_test(shell, path.clone(), window, cx);
            // Importing only invalid/incompatible files shows an info dialog.
            shell.import_files_from_paths(
                vec![bad_xdc.clone(), bad_txt.clone()],
                Some(ImportFileCategory::Constraint),
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();

    let error_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("error info dialog should open");
    cx.update_window(error_dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirmation-message").is_some());
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);

    // Mixed batch imports the valid PCF file and opens an info dialog for the skipped XDC file.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.import_files_from_paths(
                vec![good_pcf.clone(), bad_xdc.clone()],
                Some(ImportFileCategory::Constraint),
                window,
                cx,
            );
        });
    })
    .unwrap();
    cx.run_until_parked();

    let skipped_dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("skipped files info dialog should open");
    cx.update_window(skipped_dialog, |_, window, cx| {
        window.render_frame(cx);
        fast_click(window, "confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, _, cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(path.parent().unwrap().join("constraint/pins.pcf").is_file());
        assert!(
            !path
                .parent()
                .unwrap()
                .join("constraint/xilinx.xdc")
                .exists()
        );
        assert_eq!(
            shell.read(cx).shared.status.borrow().as_str(),
            "Imported pins.pcf (1 skipped)"
        );
    })
    .unwrap();
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[gpui_kit::test]
fn project_panel_context_menus_expose_import_actions(cx: &mut TestAppContext) {
    let (_directory, path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.right_click("project-folder-group:Sources", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Import Source Files…").is_some());
        fast_press(window, "escape", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.right_click("project-folder-group:Constraints", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window
                .try_find_by_label("Import Constraint Files…")
                .is_some()
        );
        fast_press(window, "escape", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.right_click("project-folder-root", cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find_by_label("Import Files…").is_some());
    })
    .unwrap();
}
