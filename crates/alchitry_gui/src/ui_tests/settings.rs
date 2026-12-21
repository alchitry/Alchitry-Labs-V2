use std::fs;

use gpui_kit::{
    AppContext, TestAppContext,
    test::{TestQueryExt, TestWindowExt},
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn toolchain_settings_configure_validate_persist_and_drive_build(cx: &mut TestAppContext) {
    use crate::services::settings::SettingsStore;

    let directory = TestDirectory::new();
    let vivado_dir = directory.0.join("Vivado");
    let vivado_exe = vivado_dir.join("bin").join(if cfg!(windows) {
        "vivado.bat"
    } else {
        "vivado"
    });
    fs::create_dir_all(vivado_exe.parent().unwrap()).unwrap();
    fs::write(&vivado_exe, "").unwrap();

    let icecube_dir = directory.0.join("iCEcube2");
    let synpwrap = if cfg!(windows) {
        icecube_dir.join("sbt_backend/bin/win32/opt/synpwrap/synpwrap.exe")
    } else {
        icecube_dir.join("sbt_backend/bin/linux/opt/synpwrap/synpwrap")
    };
    fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
    fs::write(&synpwrap, "").unwrap();
    fs::create_dir_all(icecube_dir.join("synpbase")).unwrap();

    let license = directory.0.join("license.dat");
    fs::write(&license, "FEATURE").unwrap();

    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();

    cx.run_until_parked();
    let dialog_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    assert_ne!(dialog_window.window_id(), main_window.window_id());
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();
    let main_bounds = cx
        .update_window(main_window.into(), |_, window, _| window.bounds())
        .unwrap();
    let dialog_bounds = cx
        .update_window(dialog_window, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("settings-form").is_some());
            window.bounds()
        })
        .unwrap();
    assert_eq!(dialog_bounds.center(), main_bounds.center());

    // Category selection swaps the right-hand settings section.
    cx.update_window(dialog_window, |_, window, cx| {
        window.click("settings-section-line-wrap", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-editor-line-wrap").is_some());
        window.click("settings-editor-line-wrap", cx);
        window.click("settings-section-vivado", cx);
        window.render_frame(cx);

        // Invalid paths show a validation error and leave the dialog open.
        window.click("settings-vivado-input", cx);
        window.input(
            directory
                .0
                .join("missing-vivado")
                .to_string_lossy()
                .as_ref(),
            cx,
        );
        window.render_frame(cx);
        window.click("save-settings", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-form").is_some());

        // Correct the Vivado path and configure iCEcube2 and its license.
        window.click("settings-vivado-clear", cx);
        window.click("settings-vivado-input", cx);
        window.input(vivado_dir.to_string_lossy().as_ref(), cx);
        window.click("settings-section-icecube", cx);
        window.click("settings-icecube-input", cx);
        window.input(icecube_dir.to_string_lossy().as_ref(), cx);
        window.click("settings-icecube-license-input", cx);
        window.input(license.to_string_lossy().as_ref(), cx);
        window.click("settings-section-open-source", cx);
        window.render_frame(cx);
        window.click("settings-cu-open-source-build", cx);
        window.click("settings-au-pt-open-source-build", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
    assert!(
        cx.update(|cx| dialog_window.update(cx, |_, _, _| ()))
            .is_err()
    );
    let reloaded = SettingsStore::load_from(settings_file.clone());
    let config = reloaded.settings().to_build_config();
    assert_eq!(config.vivado_path.as_deref(), Some(vivado_dir.as_path()));
    assert_eq!(config.icecube_path.as_deref(), Some(icecube_dir.as_path()));
    assert_eq!(config.icecube_license.as_deref(), Some(license.as_path()));
    assert_eq!(
        config.ice40_backend,
        alchitry_build::Ice40Backend::OpenSource
    );
    assert_eq!(
        config.artix7_backend,
        alchitry_build::Artix7Backend::OpenSource
    );
    assert!(reloaded.settings().editor_line_wrap);

    // Reopening repopulates saved fields; Clear remains local until Save.
    cx.update_window(main_window.into(), |_, window, cx| {
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    let reopened_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should reopen");
    cx.update_window(reopened_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-vivado-input", cx);
        let mod_key = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        window.press(&format!("{mod_key}-a"), cx);
        window.press(&format!("{mod_key}-c"), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(vivado_dir.to_string_lossy().into_owned())
        );
        window.click("settings-vivado-clear", cx);
        window.click("cancel-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
    assert_eq!(
        cx.update(|cx| { shell.read(cx).settings_store.settings().vivado_path.clone() }),
        Some(vivado_dir.clone())
    );
}

#[gpui_kit::test]
fn last_project_setting_persists_and_clears_invalid_path(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let settings_dir = TestDirectory::new();
    let settings_file = settings_dir.0.join("gui_settings.json");

    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store =
                crate::services::settings::SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        let reloaded = crate::services::settings::SettingsStore::load_from(settings_file.clone());
        assert_eq!(
            reloaded.settings().last_project.as_ref(),
            Some(&project_path)
        );

        // Missing last project is cleared cleanly without panicking.
        let missing = settings_dir.0.join("missing/missing.alp");
        shell.update(cx, |shell, cx| {
            shell.settings_store.set_last_project(Some(missing.clone()));
            shell.open_project_path(missing, window, cx);
        });
        assert_eq!(shell.read(cx).settings_store.settings().last_project, None);
    })
    .unwrap();
}

#[gpui_kit::test]
fn settings_window_smooth_scrolls_on_wheel_input(cx: &mut TestAppContext) {
    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let settings = window.find_by_label("Settings…");
        window.click(settings.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    let settings_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open");
    let (initial_top, target_scroll) = cx
        .update_window(settings_window, |_, window, cx| {
            window.render_frame(cx);
            window.click("settings-section-open-source", cx);
            window.render_frame(cx);

            let region = window.find("settings-scroll-region").bounds();
            let form = window.find("settings-form").bounds();
            let max_scroll = f64::from(f32::from(form.size.height - region.size.height));
            assert!(
                max_scroll > 100.0,
                "expected Open Source settings to overflow vertically, max scroll was {max_scroll}"
            );
            let initial_top = f64::from(f32::from(form.top()));
            let line_height = f64::from(f32::from(window.line_height()));
            let target_scroll = (3.0 * line_height).min(max_scroll);

            window.dispatch_event(
                gpui_kit::InputEvent::to_platform_input(gpui_kit::ScrollEvent {
                    position: region.center(),
                    delta: gpui_kit::ScrollDelta::Lines(gpui_kit::point(0.0, -3.0)),
                    modifiers: window.modifiers(),
                    ..Default::default()
                }),
                cx,
            );
            window.render_frame(cx);

            let first_top = f64::from(f32::from(window.find("settings-form").bounds().top()));
            let first_scroll = initial_top - first_top;
            assert!(
                first_scroll > 0.0 && first_scroll < target_scroll - 1.0,
                "settings: expected a smooth partial first step toward {target_scroll}, got {first_scroll}"
            );
            (initial_top, target_scroll)
        })
        .unwrap();

    let mut previous_scroll = 0.0;
    let mut saw_intermediate = false;
    for _ in 0..30 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        let current_scroll = cx
            .update_window(settings_window, |_, window, cx| {
                window.simulate_next_frame(cx);
                window.render_frame(cx);
                let form_top = f64::from(f32::from(window.find("settings-form").bounds().top()));
                initial_top - form_top
            })
            .unwrap();
        assert!(
            current_scroll + 0.01 >= previous_scroll,
            "settings: scroll moved backwards ({current_scroll} < {previous_scroll})"
        );
        if current_scroll > previous_scroll + 0.5 && current_scroll < target_scroll - 0.5 {
            saw_intermediate = true;
        }
        previous_scroll = current_scroll;
        if (current_scroll - target_scroll).abs() < 0.3 {
            break;
        }
    }

    assert!(
        saw_intermediate,
        "settings: expected multiple smooth animation steps"
    );
    assert!(
        (previous_scroll - target_scroll).abs() < 0.5,
        "settings: expected smooth scroll to settle near {target_scroll}, got {previous_scroll}"
    );
}
