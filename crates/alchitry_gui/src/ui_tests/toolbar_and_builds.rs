use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use alchitry_boards::Board;
use alchitry_build::{TimingSummary, board_bitstream_path};
use alchitry_project::set_project_board;
use gpui_kit::{
    AppContext, Entity, TestAppContext, WindowHandle,
    base::Root,
    component::dock::PanelId,
    px,
    test::{TestQueryExt, TestWindowExt},
};

use crate::{
    services::{
        board_connections::BoardConnections,
        jobs::{JobEvent, JobHandle, LoadTarget},
        settings::{SettingsStore, StaleBuildBehavior},
    },
    workspace::{BuildState, WorkspaceShell},
};

use super::support::{TestDirectory, open_project_for_ui_test, project, workspace};

#[gpui_kit::test]
fn build_toolbar_button_is_replaced_by_cancel_while_a_job_runs(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    let initial_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
            });
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(initial_buttons.0);
    assert!(!initial_buttons.1);

    let running_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.launch_job(job, "Test job", window, cx);
            });
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(!running_buttons.0);
    assert!(running_buttons.1);

    sender
        .send_blocking(JobEvent::Finished {
            message: "Test job complete".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();
    let finished_buttons = cx
        .update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            (
                window.try_find("build-project").is_some(),
                window.try_find("cancel-job").is_some(),
            )
        })
        .unwrap();
    assert!(finished_buttons.0);
    assert!(!finished_buttons.1);
}

fn ram_button_visible_for_board(cx: &mut TestAppContext, board: Board) -> bool {
    let (_directory, path) = project();
    set_project_board(&path, board).unwrap();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, path, window, cx)
        });
        window.render_frame(cx);
        window.try_find("load-ram").is_some_and(|button| {
            let size = button.bounds().size;
            size.width > px(0.) && size.height > px(0.)
        })
    })
    .unwrap()
}

#[gpui_kit::test]
fn application_menu_omits_board_selection(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        window.click("application-menu", cx);
        window.render_frame(cx);
        assert!(window.try_find_by_label("New Project").is_some());
        assert!(window.try_find_by_label("Settings…").is_some());
        assert!(window.try_find_by_label("Board").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn ram_toolbar_button_is_hidden_only_on_boards_without_ram_loading(cx: &mut TestAppContext) {
    assert!(ram_button_visible_for_board(cx, Board::Au));
    assert!(!ram_button_visible_for_board(cx, Board::Cu));
}

#[gpui_kit::test]
fn load_toolbar_buttons_disable_with_explanatory_tooltips_until_matching_board_connects(
    cx: &mut TestAppContext,
) {
    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    let load_calls: RecordedLoadCalls = Rc::new(RefCell::new(Vec::new()));
    let load_calls_hook = load_calls.clone();
    let (window_handle, shell) = workspace(cx);

    // 1. Before any project is open, load/erase buttons are disabled with an explanatory tooltip.
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for id in ["load-flash", "load-ram", "erase"] {
            let btn = window.find(id);
            assert_eq!(
                btn.disabled(),
                Some(true),
                "{id} should be disabled with no project"
            );
            assert!(
                btn.label()
                    .is_some_and(|label| label.contains("Open a project first")),
                "unexpected tooltip/label for {id}: {:?}",
                btn.label()
            );
        }
    })
    .unwrap();

    // 2. Open an Alchitry Au project with no connected boards: buttons stay disabled and ignore clicks.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell.test_load_hook = Some(Rc::new(RefCell::new(move |target| {
                let (tx, job) = JobHandle::for_test();
                load_calls_hook.borrow_mut().push((target, tx));
                job
            })));
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
        for id in ["load-flash", "load-ram", "erase"] {
            let btn = window.find(id);
            assert_eq!(
                btn.disabled(),
                Some(true),
                "{id} should be disabled with no boards"
            );
            assert!(
                btn.label()
                    .is_some_and(|label| label.contains("No Alchitry Au connected")),
                "unexpected tooltip/label for {id}: {:?}",
                btn.label()
            );
        }
        window.click("load-flash", cx);
        window.click("load-ram", cx);
        window.click("erase", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(
        load_calls.borrow().is_empty(),
        "disabled load/erase buttons must not launch load jobs"
    );

    // 3. Connecting a non-matching board keeps buttons disabled and names the connected board.
    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[Board::CuV2], cx);
    });
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        for id in ["load-flash", "load-ram", "erase"] {
            let btn = window.find(id);
            assert_eq!(
                btn.disabled(),
                Some(true),
                "{id} should stay disabled when only a different board is connected"
            );
            let label = btn.label().unwrap_or_default();
            assert!(
                label.contains("No Alchitry Au connected") && label.contains("Alchitry Cu V2"),
                "tooltip for {id} should explain mismatch: {label}"
            );
        }
    })
    .unwrap();

    // 4. Connecting a matching Alchitry Au enables all three buttons with normal tooltips.
    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[Board::CuV2, Board::Au], cx);
    });
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_ne!(window.find("load-flash").disabled(), Some(true));
        assert_eq!(window.find("load-flash").label(), Some("Load to Flash"));
        assert_ne!(window.find("load-ram").disabled(), Some(true));
        assert_eq!(
            window.find("load-ram").label(),
            Some("Load to RAM (Temporary)")
        );
        assert_ne!(window.find("erase").disabled(), Some(true));
        assert_eq!(window.find("erase").label(), Some("Erase Flash"));
    })
    .unwrap();

    // 5. Disconnecting Alchitry Au grays them out again automatically.
    cx.update(|cx| {
        BoardConnections::set_boards_for_test(&[], cx);
    });
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("load-flash").disabled(), Some(true));
        assert_eq!(window.find("load-ram").disabled(), Some(true));
        assert_eq!(window.find("erase").disabled(), Some(true));
    })
    .unwrap();
}

#[gpui_kit::test]
fn component_library_toolbar_shows_vivado_options_only_for_artix_boards(cx: &mut TestAppContext) {
    let (_directory, au_project) = project();
    set_project_board(&au_project, Board::Au).unwrap();
    let (au_window, au_shell) = workspace(cx);
    let vivado_options_visible = cx
        .update_window(au_window.into(), |_, window, cx| {
            au_shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, au_project, window, cx)
            });
            window.render_frame(cx);
            window.click("component-library", cx);
            window.render_frame(cx);
            window.find_all_by_label("Component Library").len() >= 2
                && window.try_find_by_label("Vivado IP Catalog").is_some()
                && window
                    .try_find_by_label("Generate MIG Core (DDR)")
                    .is_some()
        })
        .unwrap();
    assert!(vivado_options_visible);

    let (_directory, cu_project) = project();
    set_project_board(&cu_project, Board::Cu).unwrap();
    let (cu_window, cu_shell) = workspace(cx);
    let library_opened_directly = cx
        .update_window(cu_window.into(), |_, window, cx| {
            cu_shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, cu_project, window, cx)
            });
            window.render_frame(cx);
            window.click("component-library", cx);
            cu_shell.read(cx).dialog_window_pending
        })
        .unwrap();
    assert!(library_opened_directly);
}

#[gpui_kit::test]
fn external_vivado_tool_blocks_the_main_window_like_a_dialog(cx: &mut TestAppContext) {
    let (window_handle, shell) = workspace(cx);
    shell.update(cx, |shell, _| shell.external_tool_running = true);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_some());
    })
    .unwrap();

    shell.update(cx, |shell, _| shell.external_tool_running = false);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("dialog-modal-blocker").is_none());
    })
    .unwrap();
}

fn finish_test_build(cx: &mut TestAppContext, success: bool) -> (bool, bool) {
    let (_directory, project_path) = project();
    let (window_handle, shell) = workspace(cx);
    let (sender, job) = JobHandle::for_test();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            open_project_for_ui_test(shell, project_path, window, cx);
            *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
            shell.launch_job(job, "Building project", window, cx);
        });
        let output_id = PanelId::from(shell.read(cx).output_panel.entity_id());
        let output_dock = shell.read(cx).output_dock_area.clone();
        output_dock.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
    })
    .unwrap();
    sender
        .send_blocking(JobEvent::BuildReport {
            timing: None,
            utilization: None,
        })
        .unwrap();
    sender
        .send_blocking(JobEvent::Finished {
            message: "Build complete".to_owned(),
            success,
        })
        .unwrap();
    cx.run_until_parked();
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        (
            window
                .try_find("project-summary-region")
                .is_some_and(|element| element.visible()),
            window
                .try_find("output-region")
                .is_some_and(|element| element.visible()),
        )
    })
    .unwrap()
}

#[gpui_kit::test]
fn successful_build_focuses_project_summary_tab(cx: &mut TestAppContext) {
    let (summary_visible, output_visible) = finish_test_build(cx, true);

    assert!(summary_visible);
    assert!(!output_visible);
}

#[gpui_kit::test]
fn failed_build_keeps_output_tab_focused(cx: &mut TestAppContext) {
    let (summary_visible, output_visible) = finish_test_build(cx, false);

    assert!(!summary_visible);
    assert!(output_visible);
}

#[gpui_kit::test]
fn build_completion_sets_concise_status_bar_message(cx: &mut TestAppContext) {
    let run_case = |cx: &mut TestAppContext,
                    report: Option<Option<TimingSummary>>,
                    terminal: JobEvent|
     -> (String, Vec<String>) {
        let (_directory, project_path) = project();
        let (window_handle, shell) = workspace(cx);
        let (sender, job) = JobHandle::for_test();
        cx.update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path, window, cx);
                *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
                shell.launch_job(job, "Building project", window, cx);
            });
        })
        .unwrap();
        if let Some(timing) = report {
            sender
                .send_blocking(JobEvent::BuildReport {
                    timing: timing.map(Box::new),
                    utilization: None,
                })
                .unwrap();
        }
        sender.send_blocking(terminal).unwrap();
        cx.run_until_parked();
        cx.update_window(window_handle.into(), |_, window, cx| {
            window.render_frame(cx);
            let status = window
                .find("status-bar-message")
                .label()
                .expect("status bar message label")
                .to_owned();
            let output = shell.read(cx).shared.job_output.borrow().clone();
            (status, output)
        })
        .unwrap()
    };

    let (status, _) = run_case(
        cx,
        Some(Some(TimingSummary {
            constraints_met: true,
            wns_ns: Some(1.25),
            tns_ns: Some(0.0),
            ..Default::default()
        })),
        JobEvent::Finished {
            message: "Build Completed Successfully".to_owned(),
            success: true,
        },
    );
    assert_eq!(status, "Build Completed Successfully");

    let (status, _) = run_case(
        cx,
        Some(None),
        JobEvent::Finished {
            message: "Build Completed Successfully".to_owned(),
            success: true,
        },
    );
    assert_eq!(status, "Build Completed Successfully");

    let (status, _) = run_case(
        cx,
        Some(Some(TimingSummary {
            constraints_met: false,
            wns_ns: Some(-0.42),
            tns_ns: Some(-1.5),
            ..Default::default()
        })),
        JobEvent::Finished {
            message: "Build Completed but failed to meet timing".to_owned(),
            success: true,
        },
    );
    assert_eq!(status, "Build Completed but failed to meet timing");

    let (status, output) = run_case(
        cx,
        None,
        JobEvent::Failed("Vivado failed with exit code 1 (detailed error)".to_owned()),
    );
    assert_eq!(status, "Build Failed");
    assert!(
        output
            .iter()
            .any(|line| line.contains("Vivado failed with exit code 1")),
        "detailed build error should remain in build output: {output:?}"
    );

    let (status, _) = run_case(
        cx,
        Some(None),
        JobEvent::Finished {
            message: "verbose failure details".to_owned(),
            success: false,
        },
    );
    assert_eq!(status, "Build Failed");
}

fn set_mtime(path: &Path, secs: u64) {
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn write_test_bin(project_path: &Path, board: Board, mtime_secs: u64) {
    let build_dir = project_path.parent().unwrap().join("build");
    let bitstream = board_bitstream_path(build_dir, board);
    fs::create_dir_all(bitstream.parent().unwrap()).unwrap();
    fs::write(&bitstream, b"dummy bitstream").unwrap();
    set_mtime(&bitstream, mtime_secs);
}

fn settle_fit_dialog(cx: &mut TestAppContext, dialog: gpui_kit::AnyWindowHandle) {
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let fitted_size = cx
        .update_window(dialog, |_, window, _| window.bounds().size)
        .unwrap();
    cx.simulate_window_resize(dialog, fitted_size);
    cx.run_until_parked();
}

type RecordedBuildSenders = Rc<RefCell<Vec<async_channel::Sender<JobEvent>>>>;
type RecordedLoadCalls = Rc<RefCell<Vec<(LoadTarget, async_channel::Sender<JobEvent>)>>>;

struct StaleBitstreamHarness {
    _proj_dir: TestDirectory,
    _settings_dir: TestDirectory,
    settings_file: PathBuf,
    window_handle: WindowHandle<Root>,
    shell: Entity<WorkspaceShell>,
    build_senders: RecordedBuildSenders,
    load_calls: RecordedLoadCalls,
}

fn setup_stale_bitstream_harness(cx: &mut TestAppContext) -> StaleBitstreamHarness {
    let (proj_dir, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();
    // Create a bitstream older than the project files so it is stale.
    write_test_bin(&project_path, Board::Au, 1_000_000_000);

    let settings_dir = TestDirectory::new();
    let settings_file = settings_dir.0.join("gui_settings.json");

    let build_senders: RecordedBuildSenders = Rc::new(RefCell::new(Vec::new()));
    let load_calls: RecordedLoadCalls = Rc::new(RefCell::new(Vec::new()));

    let (window_handle, shell) = workspace(cx);
    let build_senders_hook = build_senders.clone();
    let load_calls_hook = load_calls.clone();
    cx.update_window(window_handle.into(), |_, window, cx| {
        BoardConnections::set_boards_for_test(&[Board::Au], cx);
        shell.update(cx, |shell, cx| {
            shell.settings_store = SettingsStore::load_from(settings_file.clone());
            shell.test_build_hook = Some(Rc::new(RefCell::new(move || {
                let (tx, job) = JobHandle::for_test();
                build_senders_hook.borrow_mut().push(tx);
                job
            })));
            shell.test_load_hook = Some(Rc::new(RefCell::new(move |target| {
                let (tx, job) = JobHandle::for_test();
                load_calls_hook.borrow_mut().push((target, tx));
                job
            })));
            open_project_for_ui_test(shell, project_path, window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();

    StaleBitstreamHarness {
        _proj_dir: proj_dir,
        _settings_dir: settings_dir,
        settings_file,
        window_handle,
        shell,
        build_senders,
        load_calls,
    }
}

#[gpui_kit::test]
fn stale_bitstream_cancel_does_not_build_load_or_persist_remember(cx: &mut TestAppContext) {
    let harness = setup_stale_bitstream_harness(cx);

    cx.update_window(harness.window_handle.into(), |_, window, cx| {
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| harness.shell.read(cx).dialog_window)
        .expect("stale build dialog should open");
    settle_fit_dialog(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("stale-build-remember").is_some());
        assert!(window.try_find("stale-build-rebuild").is_some());
        assert!(window.try_find("stale-build-skip").is_some());
        assert!(window.try_find("stale-build-cancel").is_some());
        let remember_bounds = window.find("stale-build-remember").bounds();
        let cancel_bounds = window.find("stale-build-cancel").bounds();
        assert!(
            remember_bounds.bottom() <= cancel_bounds.top(),
            "remember checkbox ({remember_bounds:?}) must not overlap footer ({cancel_bounds:?})"
        );
        window.click("stale-build-remember", cx);
        window.render_frame(cx);
        window.click("stale-build-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(cx.update(|cx| harness.shell.read(cx).dialog_window), None);
    assert!(harness.build_senders.borrow().is_empty());
    assert!(harness.load_calls.borrow().is_empty());
    assert_eq!(
        cx.update(|cx| harness
            .shell
            .read(cx)
            .settings_store
            .settings()
            .stale_build_behavior),
        StaleBuildBehavior::Ask
    );
}

#[gpui_kit::test]
fn stale_bitstream_skip_loads_without_remembering(cx: &mut TestAppContext) {
    let harness = setup_stale_bitstream_harness(cx);

    cx.update_window(harness.window_handle.into(), |_, window, cx| {
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| harness.shell.read(cx).dialog_window)
        .expect("stale build dialog should open");
    settle_fit_dialog(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("stale-build-skip", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(harness.load_calls.borrow().len(), 1);
    assert_eq!(harness.load_calls.borrow()[0].0, LoadTarget::Flash);
    assert!(harness.build_senders.borrow().is_empty());
    assert_eq!(
        cx.update(|cx| harness
            .shell
            .read(cx)
            .settings_store
            .settings()
            .stale_build_behavior),
        StaleBuildBehavior::Ask
    );
}

#[gpui_kit::test]
fn stale_bitstream_remember_rebuild_persists_builds_and_auto_loads(cx: &mut TestAppContext) {
    let harness = setup_stale_bitstream_harness(cx);

    cx.update_window(harness.window_handle.into(), |_, window, cx| {
        window.click("load-ram", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| harness.shell.read(cx).dialog_window)
        .expect("stale build dialog should open for RAM load");
    settle_fit_dialog(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("stale-build-remember", cx);
        window.render_frame(cx);
        window.click("stale-build-rebuild", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(harness.build_senders.borrow().len(), 1);
    assert!(harness.load_calls.borrow().is_empty());
    assert_eq!(
        SettingsStore::load_from(harness.settings_file.clone())
            .settings()
            .stale_build_behavior,
        StaleBuildBehavior::Rebuild
    );
    harness.build_senders.borrow()[0]
        .send_blocking(JobEvent::Finished {
            message: "Build complete".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // Follow-up load runs directly without re-opening the stale dialog or looping builds.
    assert_eq!(cx.update(|cx| harness.shell.read(cx).dialog_window), None);
    assert_eq!(harness.build_senders.borrow().len(), 1);
    assert_eq!(harness.load_calls.borrow().len(), 1);
    assert_eq!(harness.load_calls.borrow()[0].0, LoadTarget::Ram);
    harness.load_calls.borrow()[0]
        .1
        .send_blocking(JobEvent::Finished {
            message: "Loaded".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // Subsequent stale load with remembered "Rebuild" automatically builds without prompting.
    cx.update_window(harness.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| harness.shell.read(cx).dialog_window), None);
    assert_eq!(harness.build_senders.borrow().len(), 2);
}

#[gpui_kit::test]
fn stale_bitstream_remember_skip_loads_directly_without_prompting(cx: &mut TestAppContext) {
    let harness = setup_stale_bitstream_harness(cx);

    cx.update_window(harness.window_handle.into(), |_, window, cx| {
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| harness.shell.read(cx).dialog_window)
        .expect("stale build dialog should open");
    settle_fit_dialog(cx, dialog);
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("stale-build-remember", cx);
        window.render_frame(cx);
        window.click("stale-build-skip", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(
        SettingsStore::load_from(harness.settings_file.clone())
            .settings()
            .stale_build_behavior,
        StaleBuildBehavior::Skip
    );
    assert_eq!(harness.load_calls.borrow().len(), 1);
    harness.load_calls.borrow()[0]
        .1
        .send_blocking(JobEvent::Finished {
            message: "Loaded".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // Subsequent load skips the stale dialog and loads immediately.
    cx.update_window(harness.window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| harness.shell.read(cx).dialog_window), None);
    assert_eq!(harness.load_calls.borrow().len(), 2);
}

#[gpui_kit::test]
fn fresh_missing_and_erase_loads_do_not_trigger_stale_prompt(cx: &mut TestAppContext) {
    let (_directory, project_path) = project();
    set_project_board(&project_path, Board::Au).unwrap();

    let load_calls: RecordedLoadCalls = Rc::new(RefCell::new(Vec::new()));
    let (window_handle, shell) = workspace(cx);
    let load_calls_hook = load_calls.clone();

    cx.update_window(window_handle.into(), |_, window, cx| {
        BoardConnections::set_boards_for_test(&[Board::Au], cx);
        shell.update(cx, |shell, cx| {
            shell.test_load_hook = Some(Rc::new(RefCell::new(move |target| {
                let (tx, job) = JobHandle::for_test();
                load_calls_hook.borrow_mut().push((target, tx));
                job
            })));
            open_project_for_ui_test(shell, project_path.clone(), window, cx);
        });
        window.render_frame(cx);
        // Missing .bin: no stale dialog, proceeds straight to load job.
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    assert_eq!(load_calls.borrow().len(), 1);
    load_calls.borrow()[0]
        .1
        .send_blocking(JobEvent::Finished {
            message: "Done".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // Fresh .bin (newer than project files): no stale dialog.
    let future_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + 3600;
    write_test_bin(&project_path, Board::Au, future_secs);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("load-flash", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    assert_eq!(load_calls.borrow().len(), 2);
    load_calls.borrow()[1]
        .1
        .send_blocking(JobEvent::Finished {
            message: "Done".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // Stale .bin + Erase: erase does not load a bitstream, so no stale dialog.
    write_test_bin(&project_path, Board::Au, 1_000_000_000);
    cx.update_window(window_handle.into(), |_, window, cx| {
        window.render_frame(cx);
        window.click("erase", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| shell.read(cx).dialog_window), None);
    assert_eq!(load_calls.borrow().len(), 3);
    assert_eq!(load_calls.borrow()[2].0, LoadTarget::Erase);
}

#[gpui_kit::test]
fn build_autosaves_dirty_documents_and_cancels_when_save_fails(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let build_senders: RecordedBuildSenders = Rc::new(RefCell::new(Vec::new()));
    let build_senders_hook = build_senders.clone();

    let (window_handle, shell) = workspace(cx);
    let top_id = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                shell.test_build_hook = Some(Rc::new(RefCell::new(move || {
                    let (tx, job) = JobHandle::for_test();
                    build_senders_hook.borrow_mut().push(tx);
                    job
                })));
                open_project_for_ui_test(shell, project_path, window, cx);
                shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| doc.path == top_path)
                    .unwrap()
                    .id
            })
        })
        .unwrap();

    // 1. Save path: triggering Build with a saveable dirty document saves it to disk and launches the build.
    let saved_edit = "module alchitry_top () {\n    // saved before build\n}\n";
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, _| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_id, saved_edit.to_owned())
            );
        });
        window.render_frame(cx);
        window.click("build-project", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(fs::read_to_string(&top_path).unwrap(), saved_edit);
    assert_eq!(build_senders.borrow().len(), 1);
    assert!(!cx.update(|cx| {
        shell
            .read(cx)
            .shared
            .documents
            .borrow()
            .has_unsaved_changes()
    }));

    build_senders.borrow()[0]
        .send_blocking(JobEvent::Finished {
            message: "Build complete".to_owned(),
            success: true,
        })
        .unwrap();
    cx.run_until_parked();

    // 2. Unwritable path (allow_discard = false): replacing the file with a directory makes save fail,
    //    so Build cancels with an error status instead of launching a stale build.
    fs::remove_file(&top_path).unwrap();
    fs::create_dir(&top_path).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, _| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_id, "// cannot save\n".to_owned())
            );
        });
        window.render_frame(cx);
        window.click("build-project", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert_eq!(build_senders.borrow().len(), 1);
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert!(
            shell
                .read(cx)
                .shared
                .status
                .borrow()
                .contains("Could not save changes before you run the build")
        );
    });
}

#[gpui_kit::test]
fn unsaved_changes_confirmation_dialog_supports_cancel_and_discard(cx: &mut TestAppContext) {
    let (directory, project_path) = project();
    let new_workspace_dir = TestDirectory::new();
    let top_path = directory.0.join("project/source/alchitry_top.luc");
    let (window_handle, shell) = workspace(cx);

    let (top_id, template) = cx
        .update_window(window_handle.into(), |_, window, cx| {
            shell.update(cx, |shell, cx| {
                open_project_for_ui_test(shell, project_path.clone(), window, cx);
                let top_id = shell
                    .shared
                    .documents
                    .borrow()
                    .iter()
                    .find(|doc| doc.path == top_path)
                    .unwrap()
                    .id;
                let template = shell.templates[0].clone();
                (top_id, template)
            })
        })
        .unwrap();

    // Make the dirty file unwritable so `with_unsaved_confirmation(..., allow_discard: true)`
    // opens the confirmation dialog offering "Continue Anyway" (discard) vs "Cancel".
    fs::remove_file(&top_path).unwrap();
    fs::create_dir(&top_path).unwrap();
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            assert!(
                shell
                    .shared
                    .documents
                    .borrow_mut()
                    .update_text(top_id, "// unsaved edit\n".to_owned())
            );
            shell
                .create_project_from_template(
                    template.clone(),
                    "Replacement Project".to_owned(),
                    template.compatible_boards[0],
                    new_workspace_dir.0.clone(),
                    window,
                    cx,
                )
                .unwrap();
        });
    })
    .unwrap();
    cx.run_until_parked();

    // 1. Clicking Cancel keeps the current project open and does not create the replacement project.
    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("unsaved changes confirmation dialog should open");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-cancel", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(!new_workspace_dir.0.join("Replacement Project").exists());
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .map(|s| s.info.path.clone()),
            Some(project_path.clone())
        );
        assert!(
            shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .has_unsaved_changes()
        );
    });

    // 2. Re-triggering and clicking Continue Anyway discards the unsaved changes and switches projects.
    cx.update_window(window_handle.into(), |_, window, cx| {
        shell.update(cx, |shell, cx| {
            shell
                .create_project_from_template(
                    template.clone(),
                    "Replacement Project".to_owned(),
                    template.compatible_boards[0],
                    new_workspace_dir.0.clone(),
                    window,
                    cx,
                )
                .unwrap();
        });
    })
    .unwrap();
    cx.run_until_parked();

    let dialog = cx
        .update(|cx| shell.read(cx).dialog_window)
        .expect("unsaved changes confirmation dialog should reopen");
    cx.update_window(dialog, |_, window, cx| {
        window.render_frame(cx);
        window.click("confirmation-confirm", cx);
    })
    .unwrap();
    cx.run_until_parked();

    assert!(new_workspace_dir.0.join("Replacement Project").is_dir());
    cx.update(|cx| {
        assert_eq!(shell.read(cx).dialog_window, None);
        assert_eq!(
            shell
                .read(cx)
                .shared
                .session
                .borrow()
                .as_ref()
                .map(|s| s.info.name.as_str()),
            Some("Replacement Project")
        );
        assert!(
            !shell
                .read(cx)
                .shared
                .documents
                .borrow()
                .has_unsaved_changes()
        );
    });
}
