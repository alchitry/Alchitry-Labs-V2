use std::{cell::RefCell, fs, path::PathBuf, rc::Rc};

use alchitry_boards::Board;
use alchitry_interface::LoadStage;
use gpui_kit::{
    AppContext, Context, Entity, TestAppContext, WindowHandle,
    base::Root,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    services::{
        jobs::{JobEvent, JobHandle, LoadEvent, LoadTarget},
        settings::{AppWindowMode, SettingsStore, ThemeMode, ToolSettings},
    },
    windows::{
        LoaderWindow,
        loader::{IndexedBoard, LOADER_DEFAULT_HEIGHT, LOADER_DEFAULT_WIDTH},
    },
    workspace::LaunchConfig,
};

use super::support::{TestDirectory, workspace};

fn loader_window(
    cx: &mut TestAppContext,
    settings: ToolSettings,
    initial_bin: Option<PathBuf>,
) -> (WindowHandle<Root>, Entity<LoaderWindow>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::LabsTheme::from_settings(&settings).apply(cx);
        crate::workspace::register_keybindings(cx);
    });
    let mut loader = None;
    let window = cx.open_window(
        size(px(LOADER_DEFAULT_WIDTH), px(LOADER_DEFAULT_HEIGHT)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| {
                LoaderWindow::new_with_settings(
                    SettingsStore::in_memory(settings),
                    initial_bin,
                    window,
                    cx,
                )
            });
            loader = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    (window, loader.unwrap())
}

#[test]
fn launch_config_parses_flags_and_file_extensions() {
    assert_eq!(
        LaunchConfig::from_args(["--loader"]),
        LaunchConfig {
            mode: Some(AppWindowMode::Loader),
            initial_bin: None,
        }
    );
    assert_eq!(
        LaunchConfig::from_args(["--labs"]),
        LaunchConfig {
            mode: Some(AppWindowMode::Labs),
            initial_bin: None,
        }
    );
    assert_eq!(
        LaunchConfig::from_args(["/tmp/alchitry_top.bin"]),
        LaunchConfig {
            mode: Some(AppWindowMode::Loader),
            initial_bin: Some(PathBuf::from("/tmp/alchitry_top.bin")),
        }
    );
    assert_eq!(
        LaunchConfig::from_args(["/tmp/project.alp"]),
        LaunchConfig {
            mode: Some(AppWindowMode::Labs),
            initial_bin: None,
        }
    );
}

#[gpui_kit::test]
fn labs_main_menu_places_switch_to_loader_last_and_opens_loader(cx: &mut TestAppContext) {
    let (main_window, shell) = workspace(cx);
    let closed_remaining_counts = Rc::new(RefCell::new(Vec::new()));
    let observed_counts = closed_remaining_counts.clone();
    let _closed_sub = cx.update(|cx| {
        cx.on_window_closed(move |cx, _| {
            observed_counts.borrow_mut().push(cx.windows().len());
        })
    });

    cx.update_window(main_window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("application-menu", cx);
        let settings_item = window.find_by_label("Settings…");
        let loader_item = window.find_by_label("Switch to Alchitry Loader");
        assert!(
            loader_item.bounds().top() > settings_item.bounds().bottom(),
            "Switch to Alchitry Loader should appear after Settings… as the last option in the main menu"
        );
        window.click(loader_item.path().last().unwrap().clone(), cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| shell.read(cx).settings_store.settings().window_mode),
        AppWindowMode::Loader
    );
    assert_eq!(
        *closed_remaining_counts.borrow(),
        vec![1],
        "Labs window must close only after the Loader window is already open (otherwise GPUI quits on empty windows)"
    );

    let open_windows = cx.update(|cx| cx.windows());
    assert_eq!(
        open_windows.len(),
        1,
        "only the new Loader window should remain open after switching"
    );
    assert!(
        cx.update_window(open_windows[0], |_, window, cx| {
            window.render_frame(cx);
            window.try_find("alchitry-loader-root").is_some()
        })
        .unwrap_or(false),
        "switching from Labs should open the Loader window"
    );
}

#[gpui_kit::test]
fn loader_has_no_serial_terminal_button_and_switches_back_to_labs(cx: &mut TestAppContext) {
    let (window_handle, loader) = loader_window(cx, ToolSettings::default(), None);
    let closed_remaining_counts = Rc::new(RefCell::new(Vec::new()));
    let observed_counts = closed_remaining_counts.clone();
    let _closed_sub = cx.update(|cx| {
        cx.on_window_closed(move |cx, _| {
            observed_counts.borrow_mut().push(cx.windows().len());
        })
    });

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("serial-terminal").is_none());
        assert!(window.try_find("loader-switch-to-labs").is_some());
        assert!(window.try_find("loader-open-settings").is_some());
        assert!(window.try_find("loader-progress-panel").is_some());

        window.click("loader-switch-to-labs", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| loader.read(cx).settings_store.settings().window_mode),
        AppWindowMode::Labs
    );
    assert_eq!(
        *closed_remaining_counts.borrow(),
        vec![1],
        "Loader window must close only after the Labs window is already open (otherwise GPUI quits on empty windows)"
    );

    let open_windows = cx.update(|cx| cx.windows());
    assert_eq!(
        open_windows.len(),
        1,
        "only the new Labs window should remain open after switching"
    );
    assert!(
        cx.update_window(open_windows[0], |_, window, cx| {
            window.render_frame(cx);
            window.try_find("application-menu").is_some()
        })
        .unwrap_or(false),
        "switching from Loader should open the Labs window"
    );
}

#[gpui_kit::test]
fn loader_settings_button_opens_shared_settings_window_and_applies_theme(cx: &mut TestAppContext) {
    let (window_handle, loader) = loader_window(cx, ToolSettings::default(), None);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("alchitry-logo-badge").is_none());
        window.click("loader-open-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog_window = cx
        .update(|cx| loader.read(cx).dialog_window)
        .expect("settings dialog should open from Loader");

    cx.update_window(dialog_window, |_, window, cx| {
        window.render_frame(cx);
        window.click("settings-section-theme", cx);
        window.render_frame(cx);
        window.click("settings-theme-light", cx);
        window.click("save-settings", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(
        cx.update(|cx| loader.read(cx).settings_store.settings().theme),
        ThemeMode::Light
    );
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("alchitry-logo-badge").is_some(),
            "applying Light theme in shared SettingsWindow should update Loader immediately"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn loader_recent_chips_and_progress_panel_keep_constant_height_during_load(
    cx: &mut TestAppContext,
) {
    let dir = TestDirectory::new();
    let bin_a = dir.0.join("blinker.bin");
    let bin_b = dir.0.join("counter.bin");
    fs::write(&bin_a, vec![0xAA; 2048]).unwrap();
    fs::write(&bin_b, vec![0x55; 4096]).unwrap();

    let settings = ToolSettings {
        loader_bin_file: Some(bin_a.clone()),
        loader_recent_files: vec![bin_a.clone(), bin_b.clone()],
        ..ToolSettings::default()
    };
    let (window_handle, loader) = loader_window(cx, settings, None);

    let (sender, job_handle) = JobHandle::for_test();
    let job_slot = Rc::new(RefCell::new(Some(job_handle)));
    let captured_target = Rc::new(RefCell::new(None));
    let captured_bin = Rc::new(RefCell::new(None));

    let job_slot_hook = job_slot.clone();
    let target_hook = captured_target.clone();
    let bin_hook = captured_bin.clone();

    let idle_progress_bounds = cx
        .update_window(window_handle.into(), |_, window, cx| {
            loader.update(cx, |loader, cx| {
                loader.set_detected_boards_list(
                    vec![
                        IndexedBoard {
                            board: Board::AuV2T35,
                            index: 0,
                        },
                        IndexedBoard {
                            board: Board::CuV2,
                            index: 0,
                        },
                    ],
                    cx,
                );
                loader.test_load_hook = Some(Rc::new(RefCell::new(
                    move |_board, _index, bin, target, _backend| {
                        *target_hook.borrow_mut() = Some(target);
                        *bin_hook.borrow_mut() = bin;
                        job_slot_hook.borrow_mut().take().unwrap()
                    },
                )));
            });
            window.render_frame(cx);

            // Click second recent chip and verify bin input updates.
            window.click(("loader-recent-chip", 1usize), cx);
            window.render_frame(cx);
            assert_eq!(
                loader.read(cx).bin_input.read(cx).value().as_str(),
                bin_b.to_string_lossy().as_ref()
            );

            let bounds = window.find("loader-progress-panel").bounds();
            // Start Program Flash.
            window.click("loader-program-flash", cx);
            window.render_frame(cx);
            bounds
        })
        .unwrap();

    assert_eq!(*captured_target.borrow(), Some(LoadTarget::Flash));
    assert_eq!(*captured_bin.borrow(), Some(bin_b.clone()));

    // Drive load stages and verify panel height stays constant.
    sender
        .send_blocking(JobEvent::Load(LoadEvent::Started {
            board: Some(Board::AuV2T35),
            target: LoadTarget::Flash,
            file_name: Some("counter.bin".to_owned()),
            total_bytes: Some(4096),
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Load(LoadEvent::Stage(LoadStage::CheckingIdcode)))
        .unwrap();
    sender
        .send_blocking(JobEvent::Load(LoadEvent::Stage(LoadStage::ReadingFlashId)))
        .unwrap();
    sender
        .send_blocking(JobEvent::Load(LoadEvent::FlashId(0x00EF_4016)))
        .unwrap();
    sender
        .send_blocking(JobEvent::Load(LoadEvent::Stage(
            LoadStage::ProgrammingFlash { total_bytes: 4096 },
        )))
        .unwrap();
    sender
        .send_blocking(JobEvent::Load(LoadEvent::Progress {
            current: 2048,
            total: 4096,
        }))
        .unwrap();
    cx.run_until_parked();

    let running_progress_bounds = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("loader-progress-title").label(),
                Some("Loading to Flash")
            );
            window.find("loader-progress-panel").bounds()
        })
        .unwrap();
    assert!(
        (running_progress_bounds.size.height - idle_progress_bounds.size.height).abs() <= px(1.),
        "progress panel height should remain stable during load: idle={idle_progress_bounds:?}, running={running_progress_bounds:?}"
    );

    sender
        .send_blocking(JobEvent::Load(LoadEvent::Succeeded {
            message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    let done_progress_bounds = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("loader-progress-title").label(),
                Some("Loaded to Flash")
            );
            window.find("loader-progress-panel").bounds()
        })
        .unwrap();
    assert!(
        (done_progress_bounds.size.height - idle_progress_bounds.size.height).abs() <= px(1.),
        "progress panel height should remain stable after load finishes"
    );
}
