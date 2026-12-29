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
        board_connections::BoardConnections,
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

fn make_test_bit_file(
    design: Option<&str>,
    part: Option<&str>,
    date: Option<&str>,
    time: Option<&str>,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = vec![
        0x00, 0x09, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x0F, 0xF0, 0x00, 0x00, 0x01,
    ];
    if let Some(d) = design {
        let mut bytes = d.as_bytes().to_vec();
        bytes.push(0);
        out.push(b'a');
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
    if let Some(p) = part {
        let mut bytes = p.as_bytes().to_vec();
        bytes.push(0);
        out.push(b'b');
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
    if let Some(date) = date {
        let mut bytes = date.as_bytes().to_vec();
        bytes.push(0);
        out.push(b'c');
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
    if let Some(time) = time {
        let mut bytes = time.as_bytes().to_vec();
        bytes.push(0);
        out.push(b'd');
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(&bytes);
    }
    out.push(b'e');
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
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
        LaunchConfig::from_args(["/tmp/alchitry_au_v2_35t.bit"]),
        LaunchConfig {
            mode: Some(AppWindowMode::Loader),
            initial_bin: Some(PathBuf::from("/tmp/alchitry_au_v2_35t.bit")),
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
fn loader_board_section_is_single_line_and_auto_refreshes_without_refresh_ui(
    cx: &mut TestAppContext,
) {
    let (window_handle, loader) = loader_window(cx, ToolSettings::default(), None);

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);

        // Scan button, connected pill, and FPGA tag are removed.
        assert!(window.try_find("loader-rescan-boards").is_none());
        assert!(window.try_find("loader-board-status-pill").is_none());
        assert!(window.try_find("loader-board-capabilities").is_none());

        // Board card takes a single compact horizontal row (selector + card padding/border).
        let card_bounds = window.find("loader-board-card").bounds();
        let selector = window.find("loader-board-selector");
        let selector_bounds = selector.bounds();
        assert!(
            card_bounds.size.height <= selector_bounds.size.height + px(30.),
            "board card should take up one line, card={:?}, selector={:?}",
            card_bounds.size,
            selector_bounds.size
        );

        // When no boards are attached, the selector is disabled (no click-to-scan) and
        // load/erase action buttons are disabled.
        assert_eq!(selector.disabled(), Some(true));
        assert_eq!(window.find("loader-erase-flash").disabled(), Some(true));
        assert_eq!(window.find("loader-program-ram").disabled(), Some(true));
        assert_eq!(window.find("loader-program-flash").disabled(), Some(true));
    })
    .unwrap();

    // Central board manager detecting a board updates Loader automatically.
    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[Board::AuV2T35], cx);
    });
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(
            loader.read(cx).selected_board,
            Some(IndexedBoard {
                board: Board::AuV2T35,
                index: 0,
            })
        );
        assert_ne!(window.find("loader-board-selector").disabled(), Some(true));
        assert_ne!(window.find("loader-erase-flash").disabled(), Some(true));

        // Opening the board dropdown must not contain any Rescan/Refresh item.
        window.click("loader-board-selector", cx);
        window.render_frame(cx);
        assert!(window.find_all_by_label("Alchitry Au V2 35T").len() >= 2);
        assert!(window.try_find_by_label("Rescan USB").is_none());
        assert!(window.try_find_by_label("Refresh").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn loader_settings_button_opens_shared_settings_window_at_labs_size_and_applies_theme(
    cx: &mut TestAppContext,
) {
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

    let settings_size = cx
        .update_window(dialog_window, |_, window, cx| {
            window.render_frame(cx);
            let bounds = window.bounds().size;
            window.click("settings-section-theme", cx);
            window.render_frame(cx);
            window.click("settings-theme-light", cx);
            window.click("save-settings", cx);
            bounds
        })
        .unwrap();
    cx.run_until_parked();

    assert!(
        settings_size.width > px(LOADER_DEFAULT_WIDTH)
            && settings_size.height > px(LOADER_DEFAULT_HEIGHT),
        "Settings dialog opened from Loader should not be clamped to Loader's smaller window size: got {settings_size:?}"
    );
    assert_eq!(settings_size, size(px(1000.), px(750.)));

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
fn loader_validates_and_loads_bit_files_with_board_checks(cx: &mut TestAppContext) {
    let dir = TestDirectory::new();
    let bit_35t = dir.0.join("alchitry_au_v2_35t.bit");
    let bit_100t = dir.0.join("alchitry_au_plus.bit");
    let corrupt_bit = dir.0.join("corrupt.bit");
    fs::write(
        &bit_35t,
        make_test_bit_file(
            Some("alchitry_top"),
            Some("7a35tftg256"),
            Some("2026/12/24"),
            Some("12:00:00"),
            &vec![0xAB; 4096],
        ),
    )
    .unwrap();
    fs::write(
        &bit_100t,
        make_test_bit_file(
            Some("alchitry_top"),
            Some("xc7a100tftg256-1"),
            Some("2026/12/24"),
            Some("12:05:00"),
            &vec![0xCD; 4096],
        ),
    )
    .unwrap();
    fs::write(&corrupt_bit, b"corrupt bit contents").unwrap();

    let (window_handle, loader) = loader_window(cx, ToolSettings::default(), Some(bit_35t.clone()));
    let captured_path = Rc::new(RefCell::new(None));
    let captured_target = Rc::new(RefCell::new(None));
    let path_hook = captured_path.clone();
    let target_hook = captured_target.clone();

    cx.update_window(window_handle.into(), |_, window, cx| {
        loader.update(cx, |loader, cx| {
            loader.set_detected_boards_list(
                vec![
                    IndexedBoard {
                        board: Board::AuV2T35,
                        index: 0,
                    },
                    IndexedBoard {
                        board: Board::AuPlus,
                        index: 0,
                    },
                    IndexedBoard {
                        board: Board::CuV2,
                        index: 0,
                    },
                ],
                cx,
            );
            loader.selected_board = Some(IndexedBoard {
                board: Board::AuV2T35,
                index: 0,
            });
            loader.test_load_hook = Some(Rc::new(RefCell::new(
                move |_board, _index, path, target, _backend| {
                    *path_hook.borrow_mut() = path;
                    *target_hook.borrow_mut() = Some(target);
                    let (tx, handle) = JobHandle::for_test();
                    let _ = tx.send_blocking(JobEvent::Finished {
                        message: "Loaded.".to_owned(),
                        success: true,
                    });
                    handle
                },
            )));
        });
        window.render_frame(cx);

        // Matching .bit file is valid and displays part metadata.
        let meta = window
            .find("loader-bin-meta")
            .label()
            .unwrap_or_default()
            .to_owned();
        assert!(
            meta.contains("Valid .bit") && meta.contains("7a35tftg256"),
            "unexpected .bit meta label: {meta}"
        );

        // Program RAM works with the valid .bit file.
        window.click("loader-program-ram", cx);
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(*captured_path.borrow(), Some(bit_35t.clone()));
    assert_eq!(*captured_target.borrow(), Some(LoadTarget::Ram));

    // Selecting a 100T .bit while Au V2 35T is selected flags part mismatch and blocks loading.
    *captured_path.borrow_mut() = None;
    cx.update_window(window_handle.into(), |_, window, cx| {
        loader.update(cx, |loader, cx| {
            loader.select_bin_path(bit_100t.clone(), true, window, cx);
        });
        window.render_frame(cx);
        let meta = window
            .find("loader-bin-meta")
            .label()
            .unwrap_or_default()
            .to_owned();
        assert!(
            meta.contains("Part mismatch"),
            "expected part mismatch meta, got: {meta}"
        );
        loader.update(cx, |loader, cx| {
            loader.start_load(LoadTarget::Flash, window, cx);
        });
        window.render_frame(cx);
        assert!(captured_path.borrow().is_none());

        // Switching selected board to Au+ (100T) makes the same .bit valid.
        loader.update(cx, |loader, cx| {
            loader.selected_board = Some(IndexedBoard {
                board: Board::AuPlus,
                index: 0,
            });
            cx.notify();
        });
        window.render_frame(cx);
        let meta = window
            .find("loader-bin-meta")
            .label()
            .unwrap_or_default()
            .to_owned();
        assert!(
            meta.contains("Valid .bit"),
            "expected valid .bit for Au+, got: {meta}"
        );

        // Switching selected board to Cu V2 (iCE40) rejects .bit files.
        loader.update(cx, |loader, cx| {
            loader.selected_board = Some(IndexedBoard {
                board: Board::CuV2,
                index: 0,
            });
            cx.notify();
        });
        window.render_frame(cx);
        let meta = window
            .find("loader-bin-meta")
            .label()
            .unwrap_or_default()
            .to_owned();
        assert!(
            meta.contains(".bin only"),
            "expected iCE40 .bit rejection meta, got: {meta}"
        );

        // Corrupt .bit file is flagged on Xilinx boards too.
        loader.update(cx, |loader, cx| {
            loader.selected_board = Some(IndexedBoard {
                board: Board::AuV2T35,
                index: 0,
            });
            loader.select_bin_path(corrupt_bit.clone(), false, window, cx);
        });
        window.render_frame(cx);
        let meta = window
            .find("loader-bin-meta")
            .label()
            .unwrap_or_default()
            .to_owned();
        assert!(
            !meta.contains("Valid"),
            "corrupt .bit should not be valid, got: {meta}"
        );
    })
    .unwrap();
}

#[gpui_kit::test]
fn loader_window_and_loading_status_content_scroll_when_space_is_tight(cx: &mut TestAppContext) {
    // Open Loader in a short window so the whole window must scroll vertically,
    // and populate a long error detail so the loading status section also overflows.
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::LabsTheme::from_settings(&ToolSettings::default()).apply(cx);
        crate::workspace::register_keybindings(cx);
    });
    let mut loader = None;
    let window_handle = cx.open_window(
        size(px(LOADER_DEFAULT_WIDTH), px(360.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| {
                LoaderWindow::new_with_settings(
                    SettingsStore::in_memory(ToolSettings::default()),
                    None,
                    window,
                    cx,
                )
            });
            loader = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    let loader = loader.unwrap();

    let (sender, job_handle) = JobHandle::for_test();
    let job_slot = Rc::new(RefCell::new(Some(job_handle)));
    let dir = TestDirectory::new();
    let bin = dir.0.join("top.bin");
    fs::write(&bin, vec![0xAA; 1024]).unwrap();

    cx.update_window(window_handle.into(), |_, window, cx| {
        loader.update(cx, |loader, cx| {
            loader.set_detected_boards_list(
                vec![IndexedBoard {
                    board: Board::AuV2T35,
                    index: 0,
                }],
                cx,
            );
            loader.select_bin_path(bin.clone(), true, window, cx);
            let slot = job_slot.clone();
            loader.test_load_hook = Some(Rc::new(RefCell::new(move |_, _, _, _, _| {
                slot.borrow_mut().take().unwrap()
            })));
            loader.start_load(LoadTarget::Flash, window, cx);
        });
    })
    .unwrap();

    sender
        .send_blocking(JobEvent::Load(LoadEvent::Stage(
            LoadStage::ProgrammingFlash { total_bytes: 1024 },
        )))
        .unwrap();
    sender
        .send_blocking(JobEvent::Load(LoadEvent::Failed {
            kind: crate::services::jobs::LoadFailureKind::Hardware,
            title: "Flash programming failed".to_owned(),
            summary: "Flash programming failed while verifying sectors.".to_owned(),
            detail: Some(
                (0..12)
                    .map(|i| {
                        format!("Diagnostic line {i}: sector verify mismatch at offset 0x{i:04x}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        }))
        .unwrap();
    sender
        .send_blocking(JobEvent::Failed("Flash programming failed".to_owned()))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        let window_max = loader
            .read(cx)
            .window_scroll
            .scroll_handle()
            .max_offset()
            .y;
        let status_max = loader
            .read(cx)
            .status_scroll
            .scroll_handle()
            .max_offset()
            .y;
        assert!(
            window_max > px(0.),
            "whole Loader window should be vertically scrollable when space is tight (max_offset={window_max:?})"
        );
        assert!(
            status_max > px(0.),
            "loading status section content should be vertically scrollable when it overflows (max_offset={status_max:?})"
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
