use std::{fs, path::PathBuf};

use alchitry_boards::Board;
use alchitry_library::list_templates;
use alchitry_project::default_board_bitstream_xdc;
use alchitry_toolchain::{
    GitStore, InstallKind, Installed, InstalledOpenXc7, OpenXc7Store, Platform, Profile, Release,
    SmokeReport, Store, TyStore, supported_profiles,
};
use gpui_kit::{
    AnyWindowHandle, AppContext, Entity, TestAppContext, WindowHandle,
    base::Root,
    component::ActiveTheme,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    services::{
        settings::{SettingsStore, StaleBuildBehavior, ThemeMode, ToolSettings},
        toolchain::{Stores, ToolchainManager},
    },
    windows::SettingsWindow,
    workspace::WorkspaceShell,
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

fn mod_key(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd-{key}")
    } else {
        format!("ctrl-{key}")
    }
}

fn empty_stores(dir: &TestDirectory) -> Stores {
    Stores {
        oss_cad_user: Store::at(dir.0.join("oss-cad"), InstallKind::User),
        oss_cad_dev: Store::at(dir.0.join("oss-cad-dev"), InstallKind::Dev),
        openxc7_user: OpenXc7Store::at(dir.0.join("openxc7"), InstallKind::User),
        openxc7_dev: OpenXc7Store::at(dir.0.join("openxc7-dev"), InstallKind::Dev),
        ty_user: TyStore::at(dir.0.join("ty")),
        git_user: GitStore::at(dir.0.join("git")),
        use_host_env: false,
    }
}

fn seed_oss_cad_install(
    store: &Store,
    id: &str,
    date: &str,
    kind: InstallKind,
    profiles: Vec<Profile>,
) {
    let host = Platform::host().unwrap();
    let root = store.root().join(id);
    fs::create_dir_all(&root).unwrap();
    let installed = Installed {
        id: id.to_owned(),
        root: root.clone(),
        kind,
        release: Release {
            id: id.to_owned(),
            date: date.to_owned(),
            platform: host.key().to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        },
        profiles,
        size_bytes: 256 * 1024 * 1024,
        smoke: SmokeReport::default(),
        installed_at: "0".to_owned(),
    };
    fs::write(
        root.join("toolchain.json"),
        serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();
}

fn open_settings_dialog(
    cx: &mut TestAppContext,
    main_window: WindowHandle<Root>,
    shell: &Entity<WorkspaceShell>,
) -> AnyWindowHandle {
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let item = window.find_by_label("Settings…");
        window.click(item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update(|cx| shell.read(cx).dialog_window)
        .expect("settings dialog should open")
}

fn create_fake_vivado_and_icecube(dir: &TestDirectory) -> (PathBuf, PathBuf, PathBuf) {
    let vivado_dir = dir.0.join("Vivado");
    let vivado_exe = vivado_dir.join("bin").join(if cfg!(windows) {
        "vivado.bat"
    } else {
        "vivado"
    });
    fs::create_dir_all(vivado_exe.parent().unwrap()).unwrap();
    fs::write(&vivado_exe, "").unwrap();

    let icecube_dir = dir.0.join("iCEcube2");
    let synpwrap = if cfg!(windows) {
        icecube_dir.join("sbt_backend/bin/win32/opt/synpwrap/synpwrap.exe")
    } else {
        icecube_dir.join("sbt_backend/bin/linux/opt/synpwrap/synpwrap")
    };
    fs::create_dir_all(synpwrap.parent().unwrap()).unwrap();
    fs::write(&synpwrap, "").unwrap();
    fs::create_dir_all(icecube_dir.join("synpbase")).unwrap();

    let license = dir.0.join("license.dat");
    fs::write(&license, "FEATURE").unwrap();

    (vivado_dir, icecube_dir, license)
}

fn create_user_library_with_pulse(dir: &TestDirectory) -> PathBuf {
    let user_lib = dir.0.join("user_library");
    fs::create_dir_all(user_lib.join("components/Custom")).unwrap();
    fs::write(
        user_lib.join("components/Custom/user_pulse.luc"),
        "/**\n\"name\": \"User Pulse\",\n\"description\": \"Custom user library component.\"\n**/\nmodule user_pulse (input clk, input rst, output out) {\n    reset_conditioner rc (.clk(clk), .in(rst))\n    always { out = rc.out }\n}\n",
    )
    .unwrap();
    user_lib
}

#[gpui_kit::test]
fn settings_theme_section_switches_to_light_theme_and_persists(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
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
fn settings_dialog_opens_centered_and_blocks_main_window(cx: &mut TestAppContext) {
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
    })
    .unwrap();

    let dialog_window = open_settings_dialog(cx, main_window, &shell);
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

    cx.update_window(dialog_window, |_, window, cx| {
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
    assert!(
        cx.update(|cx| dialog_window.update(cx, |_, _, _| ()))
            .is_err()
    );
}

#[gpui_kit::test]
fn settings_validates_and_persists_vivado_icecube_and_license_paths(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let stores = empty_stores(&directory);
    seed_oss_cad_install(
        &stores.oss_cad_user,
        "oss-test",
        "2026-12-08",
        InstallKind::User,
        vec![Profile::Sim, Profile::Ice40, Profile::Artix7],
    );
    stores.oss_cad_user.set_active("oss-test").unwrap();

    let host = Platform::host().unwrap();
    let openxc7_root = stores.openxc7_user.root().join("2026-12-15");
    fs::create_dir_all(&openxc7_root).unwrap();
    stores
        .openxc7_user
        .write_install(&InstalledOpenXc7 {
            version: "2026-12-15".to_owned(),
            root: openxc7_root,
            kind: InstallKind::User,
            platform: host.key().to_owned(),
            size_bytes: 0,
            installed_at: "0".to_owned(),
        })
        .unwrap();
    stores.openxc7_user.set_active("2026-12-15").unwrap();

    let (vivado_dir, icecube_dir, license) = create_fake_vivado_and_icecube(&directory);
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            shell.toolchain_stores_override = Some(stores);
            open_project_for_ui_test(shell, project_path, window, cx);
        });
    })
    .unwrap();

    let dialog_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-vivado", cx);
        window.render_frame(cx);

        // Invalid path shows a validation error and leaves the dialog open.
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
        assert!(window.try_find("settings-cu-open-source-build").is_none());
        assert!(
            window
                .try_find("settings-au-pt-open-source-build")
                .is_none()
        );
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    let reloaded = SettingsStore::load_from(settings_file);
    let config = reloaded.settings().to_build_config();
    assert_eq!(config.vivado_path.as_deref(), Some(vivado_dir.as_path()));
    assert_eq!(config.icecube_path.as_deref(), Some(icecube_dir.as_path()));
    assert_eq!(config.icecube_license.as_deref(), Some(license.as_path()));
    assert_eq!(config.ice40_backend, alchitry_build::Ice40Backend::IceCube);
    assert_eq!(config.artix7_backend, alchitry_build::Artix7Backend::Vivado);
}

#[gpui_kit::test]
fn settings_persists_line_wrap_and_stale_build_behavior(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path, window, cx);
        });
    })
    .unwrap();

    let dialog_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-line-wrap", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-editor-line-wrap").is_some());
        window.click("settings-editor-line-wrap", cx);

        window.click("settings-section-stale-build", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-stale-build-ask").is_some());
        assert!(window.try_find("settings-stale-build-rebuild").is_some());
        assert!(window.try_find("settings-stale-build-skip").is_some());
        window.click("settings-stale-build-rebuild", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reloaded = SettingsStore::load_from(settings_file);
    assert!(reloaded.settings().editor_line_wrap);
    assert_eq!(
        reloaded.settings().stale_build_behavior,
        StaleBuildBehavior::Rebuild
    );
}

#[gpui_kit::test]
fn settings_repopulates_saved_paths_and_cancel_discards_clear(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let (vivado_dir, _, _) = create_fake_vivado_and_icecube(&directory);
    let settings_file = directory.0.join("gui_settings.json");
    let initial = ToolSettings {
        vivado_path: Some(vivado_dir.clone()),
        ..Default::default()
    };
    let mut store = SettingsStore::load_from(settings_file.clone());
    store.update(initial).unwrap();

    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, _, cx| {
        shell.update(cx, |shell, _| {
            shell.settings_store = SettingsStore::load_from(settings_file);
        });
    })
    .unwrap();

    let reopened_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(reopened_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-vivado", cx);
        window.render_frame(cx);
        window.click("settings-vivado-input", cx);
        window.press(&mod_key("a"), cx);
        window.press(&mod_key("c"), cx);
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
        cx.update(|cx| shell.read(cx).settings_store.settings().vivado_path.clone()),
        Some(vivado_dir)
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
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        let reloaded = SettingsStore::load_from(settings_file.clone());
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
    let settings_window = open_settings_dialog(cx, main_window, &shell);

    let (initial_top, target_scroll) = cx
        .update_window(settings_window, |_, window, cx| {
            window.render_frame(cx);
            window.click("settings-section-shortcuts", cx);
            window.render_frame(cx);

            let region = window.find("settings-scroll-region").bounds();
            let form = window.find("settings-form").bounds();
            let max_scroll = f64::from(f32::from(form.size.height - region.size.height));
            assert!(
                max_scroll > 100.0,
                "expected Shortcuts settings to overflow vertically, max scroll was {max_scroll}"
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

#[gpui_kit::test]
fn open_source_toolchain_settings_manage_each_download_individually(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let dir = TestDirectory::new();
    let stores = empty_stores(&dir);

    let host = Platform::host().unwrap();
    for (id, date) in [("oss-old", "2026-01-01"), ("oss-new", "2026-12-21")] {
        seed_oss_cad_install(
            &stores.oss_cad_user,
            id,
            date,
            InstallKind::User,
            vec![Profile::Sim, Profile::Ice40],
        );
    }
    stores.oss_cad_user.set_active("oss-old").unwrap();

    let artix7_supported = supported_profiles(host).unwrap().contains(&Profile::Artix7);
    if artix7_supported {
        for version in ["2026-01-01", "2026-02-01"] {
            let root = stores.openxc7_user.root().join(version);
            fs::create_dir_all(&root).unwrap();
            stores
                .openxc7_user
                .write_install(&InstalledOpenXc7 {
                    version: version.to_owned(),
                    root,
                    kind: InstallKind::User,
                    platform: host.key().to_owned(),
                    size_bytes: 120 * 1024 * 1024,
                    installed_at: "0".to_owned(),
                })
                .unwrap();
        }
        stores.openxc7_user.set_active("2026-01-01").unwrap();
    }

    let ty_bin = if cfg!(windows) { "ty.exe" } else { "ty" };
    for version in ["1.0.0", "1.1.0"] {
        let root = stores.ty_user.root().join(version);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(ty_bin), b"ty").unwrap();
    }
    stores.ty_user.set_active("1.0.0").unwrap();

    let (main_window, shell) = workspace(cx);
    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let manager = ToolchainManager::with_stores(stores.clone());
    let mut settings_view = None;
    let settings_window = cx.open_window(size(px(1000.), px(1100.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new_with_toolchain(
                shell_weak,
                main_any,
                ToolSettings::default(),
                manager,
                window,
                cx,
            )
        });
        settings_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let settings_view = settings_view.unwrap();

    cx.update_window(settings_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-open-source", cx);
        window.render_frame(cx);

        assert!(window.try_find("settings-toolchain-oss-cad-card").is_some());
        assert!(window.try_find("settings-toolchain-openxc7-card").is_some());
        assert!(window.try_find("settings-toolchain-ty-card").is_some());

        assert!(
            window
                .try_find("settings-toolchain-oss-cad-status")
                .is_none()
        );
        assert!(
            window
                .try_find("settings-toolchain-oss-cad-update")
                .is_none()
        );
        assert!(
            window
                .try_find("settings-toolchain-oss-cad-use-oss-new")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-toolchain-oss-cad-remove-oss-old")
                .is_some()
        );
        assert!(
            window
                .try_find("settings-toolchain-oss-cad-source-oss-old")
                .is_none()
        );

        if artix7_supported {
            assert!(
                window
                    .try_find("settings-toolchain-openxc7-update")
                    .is_some()
            );
            assert!(
                window
                    .try_find("settings-toolchain-openxc7-use-2026-02-01")
                    .is_some()
            );
        }
        assert!(window.try_find("settings-toolchain-ty-update").is_some());
        assert!(window.try_find("settings-toolchain-ty-use-1.1.0").is_some());
        assert!(window.try_find("settings-toolchain-update-all").is_some());

        // Activate the newer OSS CAD download via its individual Use button.
        window.click("settings-toolchain-oss-cad-use-oss-new", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while cx.update(|cx| settings_view.read(cx).is_toolchain_busy())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert!(!cx.update(|cx| settings_view.read(cx).is_toolchain_busy()));
    assert_eq!(stores.oss_cad_user.active().unwrap().id, "oss-new");

    // Clicking Remove shows a confirmation dialog; cancelling keeps the install untouched.
    cx.update_window(settings_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-toolchain-ty-remove-1.0.0", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let confirm_dialog = cx
        .update(|cx| settings_view.read(cx).confirm_dialog)
        .expect("toolchain removal confirmation dialog should open");
    cx.update_window(confirm_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| settings_view.read(cx).confirm_dialog), None);
    assert_eq!(stores.ty_user.installed_versions(), ["1.0.0", "1.1.0"]);

    // Confirming removes the older Ty download independently.
    cx.update_window(settings_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-toolchain-ty-remove-1.0.0", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let confirm_dialog = cx
        .update(|cx| settings_view.read(cx).confirm_dialog)
        .expect("toolchain removal confirmation dialog should reopen");
    cx.update_window(confirm_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while cx.update(|cx| settings_view.read(cx).is_toolchain_busy())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert!(!cx.update(|cx| settings_view.read(cx).is_toolchain_busy()));

    assert_eq!(stores.ty_user.installed_versions(), ["1.1.0"]);
    assert_eq!(stores.ty_user.active().unwrap().version, "1.1.0");
}

#[gpui_kit::test]
fn last_user_oss_cad_install_can_be_removed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (main_window, shell) = workspace(cx);
    let user_dir = TestDirectory::new();
    let user_stores = empty_stores(&user_dir);
    seed_oss_cad_install(
        &user_stores.oss_cad_user,
        "oss-only",
        "2026-12-08",
        InstallKind::User,
        vec![Profile::Sim, Profile::Ice40],
    );
    user_stores.oss_cad_user.set_active("oss-only").unwrap();

    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let manager = ToolchainManager::with_stores(user_stores.clone());
    let mut settings_view = None;
    let user_window = cx.open_window(size(px(1000.), px(900.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new_with_toolchain(
                shell_weak,
                main_any,
                ToolSettings::default(),
                manager,
                window,
                cx,
            )
        });
        settings_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let settings_view = settings_view.unwrap();

    cx.update_window(user_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-open-source", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-toolchain-oss-cad-source-oss-only")
                .is_none()
        );
        window.click("settings-toolchain-oss-cad-remove-oss-only", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let confirm_dialog = cx
        .update(|cx| settings_view.read(cx).confirm_dialog)
        .expect("OSS CAD removal confirmation dialog should open");
    cx.update_window(confirm_dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while cx.update(|cx| settings_view.read(cx).is_toolchain_busy())
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert!(!cx.update(|cx| settings_view.read(cx).is_toolchain_busy()));
    assert!(user_stores.oss_cad_user.list().is_empty());
    assert!(user_stores.oss_cad_user.active().is_none());
}

#[gpui_kit::test]
fn dev_oss_cad_install_shows_source_tag_and_hides_remove(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (main_window, shell) = workspace(cx);
    let dev_dir = TestDirectory::new();
    let dev_stores = empty_stores(&dev_dir);
    seed_oss_cad_install(
        &dev_stores.oss_cad_dev,
        "oss-dev",
        "2026-12-08",
        InstallKind::Dev,
        vec![Profile::Sim, Profile::Ice40],
    );
    dev_stores.oss_cad_dev.set_active("oss-dev").unwrap();

    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let manager = ToolchainManager::with_stores(dev_stores);
    let dev_window = cx.open_window(size(px(1000.), px(900.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new_with_toolchain(
                shell_weak,
                main_any,
                ToolSettings::default(),
                manager,
                window,
                cx,
            )
        });
        Root::new(view, window, cx)
    });

    cx.update_window(dev_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-open-source", cx);
        window.render_frame(cx);
        assert_eq!(
            window
                .find("settings-toolchain-oss-cad-source-oss-dev")
                .label(),
            Some("Dev (target)")
        );
        assert!(
            window
                .try_find("settings-toolchain-oss-cad-remove-oss-dev")
                .is_none()
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn user_library_setting_validates_and_persists_folder_path(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let user_lib = create_user_library_with_pulse(&directory);
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path, window, cx);
        });
    })
    .unwrap();

    let settings_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-user-library", cx);
        window.render_frame(cx);

        window.click("settings-user-library-input", cx);
        window.input(
            directory
                .0
                .join("missing-user-lib")
                .to_string_lossy()
                .as_ref(),
            cx,
        );
        window.render_frame(cx);
        window.click("save-settings", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("settings-form").is_some(),
            "invalid user library folder must keep settings open"
        );

        window.click("settings-user-library-clear", cx);
        window.click("settings-user-library-input", cx);
        window.input(user_lib.to_string_lossy().as_ref(), cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        SettingsStore::load_from(settings_file)
            .settings()
            .user_library_path,
        Some(user_lib)
    );
}

#[gpui_kit::test]
fn component_library_badges_user_components_and_adds_them_to_project(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let user_lib = create_user_library_with_pulse(&directory);
    let settings_file = directory.0.join("gui_settings.json");
    let settings = ToolSettings {
        user_library_path: Some(user_lib),
        ..Default::default()
    };
    let mut store = SettingsStore::load_from(settings_file.clone());
    store.update(settings).unwrap();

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
        window.click("category:Custom", cx);
        window.click("category:Conditioning", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();

    cx.update_window(library_window, |_, window, cx| {
        window.simulate_next_frame(cx);
        window.render_frame(cx);
        let user_row = window.find("component-Custom/user_pulse.luc");
        assert_eq!(user_row.label(), Some("User Pulse (User Library)"));

        window.click("component-Custom/user_pulse.luc", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("component-source-badge").label(),
            Some("User Library")
        );

        let builtin_row = window.find("component-Conditioning/reset_conditioner.luc");
        assert_eq!(
            builtin_row.label(),
            Some("Reset Conditioner (Built-in Library)")
        );
        window.click("component-Conditioning/reset_conditioner.luc", cx);
        window.render_frame(cx);
        assert_eq!(
            window.find("component-source-badge").label(),
            Some("Built-in Library")
        );

        // Check the user component and add it to the project.
        window.click(
            (
                gpui_kit::ElementId::from("component-library-tree"),
                "tree-check-Custom/user_pulse.luc".to_owned(),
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
        assert!(
            session
                .info
                .files
                .iter()
                .any(|file| file.path.ends_with("Custom/user_pulse.luc")),
            "user library component should be loaded into the project: {:?}",
            session
                .info
                .files
                .iter()
                .map(|file| &file.path)
                .collect::<Vec<_>>()
        );
        assert!(
            shell
                .read(cx)
                .shared
                .diagnostics
                .borrow()
                .iter()
                .all(|diag| !diag
                    .message
                    .contains("was not found in the component library")),
            "user library component should resolve cleanly without missing-component errors"
        );
    });
}

#[gpui_kit::test]
fn ui_scale_and_editor_text_size_settings_apply_validate_and_persist(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        assert_eq!(cx.theme().font_size, px(18.));
        assert_eq!(window.rem_size(), px(18.));
        assert_eq!(cx.theme().mono_font_size, px(20.));
    })
    .unwrap();

    let settings_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);

        // Configure UI Scale to 125%.
        window.click("settings-section-ui-scale", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-ui-scale-slider").is_some());
        assert!(window.try_find("settings-ui-scale-input").is_some());
        assert!(window.try_find("settings-ui-scale-preview").is_some());
        window.click(("settings-ui-scale-preset", 125_usize), cx);
        window.render_frame(cx);

        // Configure Editor Text Size to 16 px.
        window.click("settings-section-editor-text-size", cx);
        window.render_frame(cx);
        assert!(
            window
                .try_find("settings-editor-font-size-slider")
                .is_some()
        );
        assert!(window.try_find("settings-editor-font-size-input").is_some());
        assert!(
            window
                .try_find("settings-editor-font-size-preview")
                .is_some()
        );
        window.click(("settings-editor-font-size-preset", 16_usize), cx);
        window.render_frame(cx);

        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    // Verify theme, window rem_size, editor mono_font_size, and disk persistence.
    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(cx.theme().font_size, px(22.5));
        assert_eq!(window.rem_size(), px(22.5));
        assert_eq!(cx.theme().mono_font_size, px(20.));
    })
    .unwrap();

    let persisted = SettingsStore::load_from(settings_file.clone());
    assert_eq!(persisted.settings().ui_scale, 1.25);
    assert_eq!(persisted.settings().editor_font_size, 16.0);

    // Reopen Settings, change editor text size independently, then reset UI scale to default.
    let settings_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-ui-scale", cx);
        window.render_frame(cx);
        window.click("settings-ui-scale-reset", cx);
        window.render_frame(cx);

        window.click("settings-section-editor-text-size", cx);
        window.render_frame(cx);
        window.click(("settings-editor-font-size-preset", 24_usize), cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(cx.theme().font_size, px(18.));
        assert_eq!(window.rem_size(), px(18.));
        assert_eq!(cx.theme().mono_font_size, px(24.));
    })
    .unwrap();

    let persisted = SettingsStore::load_from(settings_file);
    assert_eq!(persisted.settings().ui_scale, 1.0);
    assert_eq!(persisted.settings().editor_font_size, 24.0);
}

#[gpui_kit::test]
fn settings_rejects_out_of_range_ui_scale_and_editor_text_size(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (main_window, shell) = workspace(cx);
    cx.update_window(main_window.into(), |_, _, cx| {
        shell.update(cx, |shell, _| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
        });
    })
    .unwrap();

    let settings_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);

        // Out-of-range UI scale (500%) keeps the dialog open and rejects save.
        window.click("settings-section-ui-scale", cx);
        window.render_frame(cx);
        let scale_input = window.find_by_label("UI scale percentage");
        window.click(scale_input.path().last().unwrap().clone(), cx);
        window.press(&mod_key("a"), cx);
        window.input("500", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("settings-form").is_some(),
            "out-of-range UI scale must keep settings dialog open"
        );

        // Fix UI scale back to 100%, then enter out-of-range editor text size (99 px).
        window.click("settings-ui-scale-reset", cx);
        window.render_frame(cx);
        window.click("settings-section-editor-text-size", cx);
        window.render_frame(cx);
        let font_input = window.find_by_label("Editor text size in pixels");
        window.click(font_input.path().last().unwrap().clone(), cx);
        window.press(&mod_key("a"), cx);
        window.input("99", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
        window.render_frame(cx);
        assert!(
            window.try_find("settings-form").is_some(),
            "out-of-range editor text size must keep settings dialog open"
        );
    })
    .unwrap();
    cx.run_until_parked();

    assert!(cx.update(|cx| shell.read(cx).dialog_window).is_some());
    let persisted = SettingsStore::load_from(settings_file);
    assert_eq!(persisted.settings().ui_scale, 1.0);
    assert_eq!(persisted.settings().editor_font_size, 20.0);
}

#[gpui_kit::test]
fn telemetry_consent_dialog_and_privacy_settings_persist_choices(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            shell.open_telemetry_consent_dialog(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let consent_window = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("telemetry consent dialog should open");
    cx.update_window(consent_window, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let fitted_size = cx
        .update_window(consent_window, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(consent_window, fitted_size);
    cx.run_until_parked();
    cx.update_window(consent_window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("telemetry-consent-analytics").is_some());
        assert!(window.try_find("telemetry-consent-crashes").is_some());
        // Uncheck crash reports, keep analytics enabled, and allow selected.
        window.click("telemetry-consent-crashes", cx);
        window.render_frame(cx);
        window.click("telemetry-consent-allow", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    let persisted = SettingsStore::load_from(settings_file.clone());
    assert_eq!(persisted.settings().send_analytics, Some(true));
    assert_eq!(persisted.settings().send_crash_reports, Some(false));

    // Open Settings -> Privacy -> Analytics & Crashes and flip both toggles.
    let settings_window = open_settings_dialog(cx, main_window, &shell);
    cx.update_window(settings_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-telemetry", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-send-analytics").is_some());
        assert!(window.try_find("settings-send-crash-reports").is_some());
        window.click("settings-send-analytics", cx);
        window.click("settings-send-crash-reports", cx);
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let persisted = SettingsStore::load_from(settings_file);
    assert_eq!(persisted.settings().send_analytics, Some(false));
    assert_eq!(persisted.settings().send_crash_reports, Some(true));
}

#[gpui_kit::test]
fn vivado_bitstream_xdc_editor_persists_custom_text_and_resets_to_default(cx: &mut TestAppContext) {
    let directory = TestDirectory::new();
    let settings_file = directory.0.join("gui_settings.json");
    let (_proj_dir, project_path) = project();
    let (main_window, shell) = workspace(cx);

    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    let board = cx.update(|cx| {
        shell
            .read(cx)
            .shared
            .session
            .borrow()
            .as_ref()
            .unwrap()
            .info
            .board
            .unwrap()
    });
    let default_xdc = default_board_bitstream_xdc(board);
    let custom_xdc =
        "set_property BITSTREAM.GENERAL.COMPRESS TRUE [current_design]\n# custom xdc\n";

    // Open Settings -> Vivado Bitstream, verify default XDC text, edit it, and save.
    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let mut settings_view = None;
    let settings_window = cx.open_window(size(px(1000.), px(750.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new(shell_weak, main_any, ToolSettings::default(), window, cx)
        });
        settings_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let settings_view = settings_view.unwrap();

    cx.update_window(settings_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-bitstream", cx);
        window.render_frame(cx);
        assert!(window.try_find("settings-bitstream-xdc-editor").is_some());
        assert!(window.try_find("settings-bitstream-reset").is_some());

        let editor = settings_view
            .read(cx)
            .bitstream_editor()
            .expect("Au project should initialize bitstream XDC editor");
        assert_eq!(editor.read(cx).value().as_ref(), default_xdc);

        editor.update(cx, |state, cx| state.set_value(custom_xdc, window, cx));
        window.render_frame(cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let saved_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&project_path).unwrap()).unwrap();
    assert_eq!(saved_json["project"]["type"], "V1.4");
    assert_eq!(saved_json["project"]["bitstreamXdc"], custom_xdc);

    // Reopen Settings, confirm custom XDC is loaded, click Reset to Default, and save.
    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let mut settings_view = None;
    let settings_window = cx.open_window(size(px(1000.), px(750.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new(shell_weak, main_any, ToolSettings::default(), window, cx)
        });
        settings_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let settings_view = settings_view.unwrap();

    cx.update_window(settings_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-bitstream", cx);
        window.render_frame(cx);

        let editor = settings_view
            .read(cx)
            .bitstream_editor()
            .expect("Au project should reload bitstream XDC editor");
        assert_eq!(editor.read(cx).value().as_ref(), custom_xdc);

        window.click("settings-bitstream-reset", cx);
        window.render_frame(cx);
        assert_eq!(editor.read(cx).value().as_ref(), default_xdc);

        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let reset_json: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&project_path).unwrap()).unwrap();
    assert!(reset_json["project"].get("bitstreamXdc").is_none());
}

#[gpui_kit::test]
fn vivado_bitstream_xdc_section_hides_editor_for_ice40_and_when_no_project_open(
    cx: &mut TestAppContext,
) {
    let (main_window, shell) = workspace(cx);

    // 1. No project open: Vivado Bitstream section hides the XDC editor and Reset button.
    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let mut no_proj_view = None;
    let no_proj_settings = cx.open_window(size(px(1000.), px(750.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new(shell_weak, main_any, ToolSettings::default(), window, cx)
        });
        no_proj_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let no_proj_view = no_proj_view.unwrap();
    cx.update_window(no_proj_settings.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-bitstream", cx);
        window.render_frame(cx);
        assert!(no_proj_view.read(cx).bitstream_editor().is_none());
        assert!(window.try_find("settings-bitstream-xdc-editor").is_none());
        assert!(window.try_find("settings-bitstream-reset").is_none());
    })
    .unwrap();

    // 2. iCE40 (Cu) project open: Vivado Bitstream section also hides the XDC editor.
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
        "Cu Bitstream Test",
        Board::Cu,
        cu_dir.0.join("Cu Bitstream Test"),
    )
    .unwrap();
    cx.update_window(main_window.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, cu_path, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    let shell_weak = shell.downgrade();
    let main_any = main_window.into();
    let mut cu_view = None;
    let cu_settings = cx.open_window(size(px(1000.), px(750.)), |window, cx| {
        let view = cx.new(|cx| {
            SettingsWindow::new(shell_weak, main_any, ToolSettings::default(), window, cx)
        });
        cu_view = Some(view.clone());
        Root::new(view, window, cx)
    });
    let cu_view = cu_view.unwrap();
    cx.update_window(cu_settings.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-bitstream", cx);
        window.render_frame(cx);
        assert!(cu_view.read(cx).bitstream_editor().is_none());
        assert!(window.try_find("settings-bitstream-xdc-editor").is_none());
        assert!(window.try_find("settings-bitstream-reset").is_none());
    })
    .unwrap();
}
