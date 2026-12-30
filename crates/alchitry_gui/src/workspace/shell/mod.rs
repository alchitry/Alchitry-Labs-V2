mod documents;
mod layout;
mod navigation;
mod session;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use alchitry_diagnostics::FileId;
use alchitry_library::{Template, list_templates};
use gpui_kit::{
    component::{
        ActiveTheme, ResizablePanelEvent, TitleBar,
        dock::{DockArea, DockEvent, DockLayout, DockSkin, PanelHandle, PanelStyle, panel_handle},
        input::InputState,
        resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    },
    prelude::FluentBuilder,
    *,
};

use crate::{
    panels::{
        BoardSimulationPanel, EditorTabPanel, EmptyEditorPanel, GitPanel, HardwareDebuggerPanel,
        OutputPanel, PinPlannerPanel, ProjectPanel, ProjectSearchPanel, ProjectSummaryPanel,
        RegisterInterfacePanel, SerialTerminalPanel, SimulationPanel, SvPreviewPanel, TimingPanel,
        simulation::SimulationModel,
    },
    services::{
        board_connections::BoardConnections,
        document::DocumentStore,
        file_watcher::DiskFingerprint,
        git::GitWorkspaceState,
        jobs::{JobControl, LoadTarget},
        settings::{
            LineWrapTarget, SavedWindowBounds, SavedWindowMode, SettingsStore, ThemeMode,
            WorkspaceLayout, load_project_workspace,
        },
    },
    ui::{
        AlchitryDockRenderer, FrameRateMonitor, FrameRateSample, SmoothScrollHandle,
        TabContextMenuHandler, TabHoverHandler, modal_backdrop, sash_handle_appearance,
    },
    workspace::{
        SharedWorkspace, command_palette::CommandPalette, load_status::LoadUiState,
        navigation::NavigationHistory, shortcuts::apply_keybindings,
        workflows::refactoring::ReferencesOverlayState,
    },
};

pub(crate) struct EditorTabEntry {
    pub(crate) panel: Entity<EditorTabPanel>,
    pub(super) _document_changed_subscription: Subscription,
    pub(super) _document_focus_lost_subscription: Subscription,
}

#[cfg(test)]
pub(crate) type TestBuildHook = Rc<RefCell<dyn FnMut() -> crate::services::jobs::JobHandle>>;
#[cfg(test)]
pub(crate) type TestLoadHook =
    Rc<RefCell<dyn FnMut(LoadTarget) -> crate::services::jobs::JobHandle>>;

#[cfg(test)]
pub(crate) type TestSimulationHook = Rc<
    RefCell<
        dyn FnMut(crate::services::jobs::SimulationJobConfig) -> crate::services::jobs::JobHandle,
    >,
>;

#[cfg(test)]
pub(crate) type TestRegenerateIpHook = Rc<
    RefCell<
        dyn FnMut(
            alchitry_boards::Board,
            Vec<std::path::PathBuf>,
        ) -> crate::services::jobs::JobHandle,
    >,
>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ProjectPanelCacheKey {
    active_file: Option<FileId>,
    active_doc_revision: u64,
    hierarchy_revision: u64,
    generation: u64,
    project_revision: u64,
    diagnostic_count: usize,
    sim_run_id: u64,
    sim_test_count: usize,
    external_state_revision: u64,
}

pub(crate) struct WorkspaceShell {
    pub(crate) dock_area: Entity<DockArea>,
    pub(crate) _dock_skin: Rc<DockSkin>,
    pub(crate) output_dock_area: Entity<DockArea>,
    pub(crate) _output_dock_skin: Rc<DockSkin>,
    pub(crate) horizontal_resizable: Entity<ResizableState>,
    pub(crate) vertical_resizable: Entity<ResizableState>,
    pub(crate) project_panel: Entity<ProjectPanel>,
    pub(crate) empty_editor_panel: Entity<EmptyEditorPanel>,
    pub(crate) editor_panels: Vec<EditorTabEntry>,
    pub(crate) serial_terminals: Vec<Entity<SerialTerminalPanel>>,
    pub(crate) register_interfaces: Vec<Entity<RegisterInterfacePanel>>,
    pub(crate) hardware_debuggers: Vec<Entity<HardwareDebuggerPanel>>,
    pub(crate) simulation_panels: Vec<Entity<SimulationPanel>>,
    pub(crate) board_simulations: Vec<Entity<BoardSimulationPanel>>,
    pub(crate) sv_preview_panels: Vec<Entity<SvPreviewPanel>>,
    pub(crate) pin_planners: Vec<Entity<PinPlannerPanel>>,
    pub(crate) timing_panels: Vec<Entity<TimingPanel>>,
    pub(crate) nextpnr_seed_counter: u64,
    pub(crate) summary_panel: Entity<ProjectSummaryPanel>,
    pub(crate) output_panel: Entity<OutputPanel>,
    pub(crate) git_panel: Entity<GitPanel>,
    pub(crate) search_panel: Entity<ProjectSearchPanel>,
    pub(crate) command_palette: Entity<CommandPalette>,
    pub(crate) shared: SharedWorkspace,
    pub(crate) templates: Vec<Template>,
    pub(crate) rename_target_file: Option<FileId>,
    pub(crate) rename_input: Entity<InputState>,
    pub(crate) rename_scroll: SmoothScrollHandle,
    pub(crate) rename_error: Option<String>,
    pub(crate) references_overlay: Option<ReferencesOverlayState>,
    pub(crate) references_focus: FocusHandle,
    pub(crate) references_scroll: SmoothScrollHandle,
    pub(crate) navigation_history: NavigationHistory,
    pub(super) suppressing_navigation_history: bool,
    pub(super) non_editor_focus_subscriptions: std::collections::HashMap<EntityId, Subscription>,
    pub(crate) settings_store: SettingsStore,
    pub(crate) board_connections: Entity<BoardConnections>,
    _board_connections_subscription: Subscription,
    pub(crate) workspace_layout: WorkspaceLayout,
    pub(crate) dialog_window: Option<AnyWindowHandle>,
    pub(crate) dialog_window_pending: bool,
    pub(super) switching_window_mode: bool,
    pub(crate) template_error: Option<String>,
    pub(crate) _dock_subscription: Subscription,
    _horizontal_resize_subscription: Subscription,
    _vertical_resize_subscription: Subscription,
    _keystroke_interceptor: Subscription,
    pub(crate) active_job: Option<JobControl>,
    pub(crate) active_job_is_build: bool,
    pub(crate) active_job_is_load: bool,
    pub(crate) active_job_is_simulation: bool,
    pub(crate) load_status: Option<LoadUiState>,
    pub(crate) load_animation_task: Option<Task<()>>,
    pub(crate) pending_load_after_build: Option<LoadTarget>,
    pub(crate) board_picker_open: bool,
    pub(crate) backend_picker_open: bool,
    pub(crate) load_pill_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) board_pill_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) backend_pill_bounds: Rc<Cell<Bounds<Pixels>>>,
    pub(crate) backend_open_source_disabled: (Option<&'static str>, Option<&'static str>),
    pub(crate) refresh_project_after_job: bool,
    pub(crate) external_tool_running: bool,
    pub(crate) pending_dialog: Option<u64>,
    pub(crate) next_dialog_id: u64,
    pub(crate) project_revision: u64,
    #[cfg_attr(test, allow(dead_code))]
    pub(crate) project_open_id: u64,
    pub(crate) git_refresh_id: u64,
    pub(crate) autosave_task: Option<Task<()>>,
    pub(super) project_file_fingerprint: Option<DiskFingerprint>,
    pub(super) project_file_deleted_warned: bool,
    pub(super) dismissed_external_hashes: std::collections::HashMap<FileId, u64>,
    _activation_subscription: Subscription,
    frame_rate: FrameRateMonitor,
    pub(crate) displayed_fps: FrameRateSample,
    pub(crate) labs_opened_tracked: bool,
    pub(super) project_panel_cache_key: Option<ProjectPanelCacheKey>,
    #[cfg(test)]
    pub(crate) toolchain_stores_override: Option<crate::services::toolchain::Stores>,
    #[cfg(test)]
    pub(crate) test_build_hook: Option<TestBuildHook>,
    #[cfg(test)]
    pub(crate) test_load_hook: Option<TestLoadHook>,
    #[cfg(test)]
    pub(crate) test_simulation_hook: Option<TestSimulationHook>,
    #[cfg(test)]
    pub(crate) test_regenerate_ip_hook: Option<TestRegenerateIpHook>,
}

impl WorkspaceShell {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings_store = {
            #[cfg(test)]
            {
                SettingsStore::in_memory(Default::default())
            }
            #[cfg(not(test))]
            {
                SettingsStore::load_default()
            }
        };
        Self::new_with_settings(settings_store, window, cx)
    }

    pub(crate) fn new_with_settings(
        settings_store: SettingsStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (templates, template_error) = match list_templates() {
            Ok(templates) => (templates, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        crate::theme::LabsTheme::from_settings(settings_store.settings()).apply(cx);
        apply_keybindings(
            settings_store.settings().keymap,
            &settings_store.settings().shortcuts,
            cx,
        );
        let shared = SharedWorkspace {
            session: Rc::new(RefCell::new(None)),
            documents: Rc::new(RefCell::new(DocumentStore::default())),
            active_file: Rc::new(RefCell::new(None)),
            generation: Rc::new(Cell::new(0)),
            diagnostics: Rc::new(RefCell::new(Vec::new())),
            hierarchy: Rc::new(RefCell::new(alchitry_project::DesignHierarchy::default())),
            hierarchy_revision: Rc::new(Cell::new(0)),
            status: Rc::new(RefCell::new("Ready".to_owned())),
            job_output: Rc::new(RefCell::new(Vec::new())),
            last_build: Rc::new(RefCell::new(None)),
            timing_highlight: Rc::new(RefCell::new(None)),
            simulation: Rc::new(RefCell::new(SimulationModel::default())),
            git: Rc::new(RefCell::new(GitWorkspaceState::default())),
            editor_line_wrap: Rc::new(Cell::new(settings_store.line_wrap(LineWrapTarget::Editor))),
            build_log_line_wrap: Rc::new(Cell::new(
                settings_store.line_wrap(LineWrapTarget::BuildLog),
            )),
            editor_scrollbar: Rc::new(Cell::new(
                settings_store.scrollbar_style(LineWrapTarget::Editor),
            )),
            build_log_scrollbar: Rc::new(Cell::new(
                settings_store.scrollbar_style(LineWrapTarget::BuildLog),
            )),
            hardware_debugger_enabled: Rc::new(Cell::new(false)),
            debugger_probe_paths: Rc::new(RefCell::new(std::collections::HashSet::new())),
        };
        let shell_weak = cx.entity().downgrade();
        let shell_for_keystrokes = shell_weak.clone();
        let main_window_handle = window.window_handle();
        let keystroke_interceptor = cx.intercept_keystrokes(move |_, event_window, cx| {
            if event_window.window_handle().window_id() != main_window_handle.window_id() {
                return;
            }
            let (blocked, dialog_window) = shell_for_keystrokes
                .update(cx, |shell, _| {
                    (shell.dialog_modal_blocked(), shell.dialog_window)
                })
                .unwrap_or_default();
            if blocked {
                cx.stop_propagation();
                if let Some(dialog_window) = dialog_window {
                    let _ = dialog_window.update(cx, |_, window, _| window.activate_window());
                }
            }
        });
        let project_panel = cx.new(|cx| ProjectPanel::new(shared.clone(), shell_weak.clone(), cx));
        let empty_editor_panel = cx
            .new(|cx| EmptyEditorPanel::new(cx.focus_handle(), shared.clone(), shell_weak.clone()));
        let output_panel =
            cx.new(|cx| OutputPanel::new(shared.clone(), shell_weak.clone(), window, cx));
        let git_panel = cx.new(|cx| GitPanel::new(shared.clone(), shell_weak.clone(), window, cx));
        let search_panel =
            cx.new(|cx| ProjectSearchPanel::new(shared.clone(), shell_weak.clone(), window, cx));
        let command_palette =
            cx.new(|cx| CommandPalette::new(shared.clone(), shell_weak.clone(), window, cx));
        let summary_panel =
            cx.new(|cx| ProjectSummaryPanel::new(shared.clone(), shell_weak.clone(), window, cx));
        let tab_hover_handler: TabHoverHandler = Rc::new(|panel, is_hovered, window, cx| {
            let changed = if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<EditorTabPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<SerialTerminalPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<RegisterInterfacePanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<HardwareDebuggerPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<SimulationPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<BoardSimulationPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<SvPreviewPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<PinPlannerPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else if let Some(tab) = PanelHandle::of(panel)
                .and_then(|handle| handle.view().downcast::<TimingPanel>().ok())
            {
                tab.update(cx, |tab, _| tab.title_hovered.replace(is_hovered)) != is_hovered
            } else {
                return;
            };
            if changed {
                window.refresh();
            }
        });
        let tab_context_menu_handler: TabContextMenuHandler =
            Rc::new(move |node_id, panel, menu, _window, cx| {
                let Some(shell) = shell_weak.upgrade() else {
                    return menu;
                };
                let panel_id = panel.panel_id(cx);
                shell.read(cx).build_tab_context_menu(
                    node_id,
                    panel_id,
                    menu,
                    shell_weak.clone(),
                    cx,
                )
            });
        let (dock_area, dock_skin) = AlchitryDockRenderer::dock_area_with_tab_handlers(
            "alchitry-editors",
            Some(1),
            Some(tab_hover_handler),
            Some(tab_context_menu_handler),
            window,
            cx,
        );
        dock_skin.set_panel_style(PanelStyle::TabBar, cx);
        dock_skin.set_close_button_visible(false, cx);
        dock_area.update(cx, |area, cx| {
            area.set_center(
                DockLayout::tabs().panel_view(panel_handle(empty_editor_panel.clone()), cx),
                window,
                cx,
            );
        });
        let (output_dock_area, output_dock_skin) =
            AlchitryDockRenderer::dock_area("alchitry-output", Some(1), window, cx);
        output_dock_skin.set_panel_style(PanelStyle::TabBar, cx);
        let output_tabs = DockLayout::tabs()
            .panel_view(panel_handle(summary_panel.clone()), cx)
            .panel_view(panel_handle(output_panel.clone()), cx)
            .panel_view(panel_handle(git_panel.clone()), cx)
            .panel_view(panel_handle(search_panel.clone()), cx);
        output_dock_area.update(cx, |area, cx| {
            area.set_locked(true, window, cx);
            area.set_center(output_tabs, window, cx);
        });
        let horizontal_resizable = cx.new(|_| ResizableState::default());
        let vertical_resizable = cx.new(|_| ResizableState::default());
        let horizontal_resize_subscription = cx.subscribe_in(
            &horizontal_resizable,
            window,
            |_, _, event: &ResizablePanelEvent, window, cx| {
                if matches!(event, ResizablePanelEvent::Resized) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.save_panel_sizes(cx));
                    });
                }
            },
        );
        let vertical_resize_subscription = cx.subscribe_in(
            &vertical_resizable,
            window,
            |_, _, event: &ResizablePanelEvent, window, cx| {
                if matches!(event, ResizablePanelEvent::Resized) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |_, cx| {
                        let _ = shell.update(cx, |shell, cx| shell.save_panel_sizes(cx));
                    });
                }
            },
        );
        let dock_subscription =
            cx.subscribe_in(&dock_area, window, |_, _, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    let shell = cx.entity().downgrade();
                    window.defer(cx, move |window, cx| {
                        let _ = shell.update(cx, |shell, cx| {
                            shell.reconcile_dock_layout(window, cx);
                            shell.save_editor_layout(cx);
                        });
                    });
                }
            });
        let activation_subscription = cx.observe_window_activation(window, |shell, window, cx| {
            shell.observe_window_activation(window, cx);
        });

        let board_connections = BoardConnections::global(cx);
        let board_connections_subscription = cx.observe(&board_connections, |_, _, cx| cx.notify());

        let frame_rate = FrameRateMonitor::new(window, cx);
        let displayed_fps = frame_rate.current();
        let references_focus = cx.focus_handle();

        #[cfg(not(test))]
        let initial_workspace_layout = settings_store
            .settings()
            .last_project
            .as_deref()
            .and_then(std::path::Path::parent)
            .and_then(|root| load_project_workspace(root).ok().flatten())
            .map(|workspace| workspace.layout)
            .unwrap_or_default();
        #[cfg(test)]
        let initial_workspace_layout = WorkspaceLayout::default();

        #[cfg_attr(test, allow(unused_mut))]
        let mut shell = Self {
            dock_area,
            _dock_skin: dock_skin,
            output_dock_area,
            _output_dock_skin: output_dock_skin,
            horizontal_resizable,
            vertical_resizable,
            project_panel,
            empty_editor_panel,
            editor_panels: Vec::new(),
            serial_terminals: Vec::new(),
            register_interfaces: Vec::new(),
            hardware_debuggers: Vec::new(),
            simulation_panels: Vec::new(),
            board_simulations: Vec::new(),
            sv_preview_panels: Vec::new(),
            pin_planners: Vec::new(),
            timing_panels: Vec::new(),
            nextpnr_seed_counter: 0,
            summary_panel,
            output_panel,
            git_panel,
            search_panel,
            command_palette,
            shared,
            templates,
            rename_target_file: None,
            rename_input: cx.new(|cx| InputState::new(window, cx).placeholder("New file name")),
            rename_scroll: SmoothScrollHandle::default(),
            rename_error: None,
            references_overlay: None,
            references_focus,
            references_scroll: SmoothScrollHandle::default(),
            navigation_history: NavigationHistory::default(),
            suppressing_navigation_history: false,
            non_editor_focus_subscriptions: std::collections::HashMap::new(),
            settings_store,
            board_connections,
            _board_connections_subscription: board_connections_subscription,
            workspace_layout: initial_workspace_layout,
            dialog_window: None,
            dialog_window_pending: false,
            switching_window_mode: false,
            template_error,
            _dock_subscription: dock_subscription,
            _keystroke_interceptor: keystroke_interceptor,
            active_job: None,
            active_job_is_build: false,
            active_job_is_load: false,
            active_job_is_simulation: false,
            load_status: None,
            load_animation_task: None,
            pending_load_after_build: None,
            board_picker_open: false,
            backend_picker_open: false,
            load_pill_bounds: Rc::new(Cell::new(Bounds::default())),
            board_pill_bounds: Rc::new(Cell::new(Bounds::default())),
            backend_pill_bounds: Rc::new(Cell::new(Bounds::default())),
            backend_open_source_disabled: (None, None),
            refresh_project_after_job: false,
            external_tool_running: false,
            pending_dialog: None,
            next_dialog_id: 0,
            project_revision: 0,
            project_open_id: 0,
            git_refresh_id: 0,
            autosave_task: None,
            project_file_fingerprint: None,
            project_file_deleted_warned: false,
            dismissed_external_hashes: std::collections::HashMap::new(),
            _activation_subscription: activation_subscription,
            frame_rate,
            displayed_fps,
            labs_opened_tracked: false,
            project_panel_cache_key: None,
            #[cfg(test)]
            toolchain_stores_override: None,
            #[cfg(test)]
            test_build_hook: None,
            #[cfg(test)]
            test_load_hook: None,
            #[cfg(test)]
            test_simulation_hook: None,
            #[cfg(test)]
            test_regenerate_ip_hook: None,
            _horizontal_resize_subscription: horizontal_resize_subscription,
            _vertical_resize_subscription: vertical_resize_subscription,
        };
        let weak_shell = cx.entity().downgrade();
        let fps_window = window.window_handle();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let updated = fps_window.update(cx, |_, window, cx| {
                    weak_shell.update(cx, |shell, cx| {
                        let show_fps = shell.settings_store.settings().show_fps;
                        if !show_fps && !shell.frame_rate.perf_log_enabled() {
                            return;
                        }
                        let sample = shell.frame_rate.sample(window, cx);
                        if show_fps && sample != shell.displayed_fps {
                            shell.displayed_fps = sample;
                            cx.notify();
                        }
                    })
                });
                if !matches!(updated, Ok(Ok(()))) {
                    break;
                }
            }
        })
        .detach();
        #[cfg(not(test))]
        {
            let weak_shell = cx.entity().downgrade();
            let window_handle = window.window_handle();
            cx.spawn(async move |_, cx| {
                use crate::services::{
                    document::ExternalFileState,
                    file_watcher::{DiskProbe, probe_file},
                };
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(1500))
                        .await;
                    let targets = window_handle
                        .update(cx, |_, _, cx| {
                            weak_shell
                                .update(cx, |shell, _| {
                                    if shell.dialog_modal_blocked() {
                                        return None;
                                    }
                                    let project_target =
                                        shell.shared.session.borrow().as_ref().map(|session| {
                                            (
                                                session.info.path.clone(),
                                                shell.project_file_fingerprint.clone(),
                                            )
                                        })?;
                                    let doc_targets = shell
                                        .shared
                                        .documents
                                        .borrow()
                                        .iter()
                                        .filter(|doc| !doc.read_only)
                                        .map(|doc| {
                                            (
                                                doc.path.clone(),
                                                doc.disk_fingerprint().cloned(),
                                                doc.external_state,
                                            )
                                        })
                                        .collect::<Vec<_>>();
                                    Some((project_target, doc_targets))
                                })
                                .ok()
                                .flatten()
                        })
                        .ok();
                    let Some(targets) = targets else {
                        break;
                    };
                    let Some(((project_path, project_fp), doc_targets)) = targets else {
                        continue;
                    };
                    let any_changed = cx
                        .background_executor()
                        .spawn(async move {
                            if !matches!(
                                probe_file(&project_path, project_fp.as_ref()),
                                DiskProbe::Unchanged
                            ) {
                                return true;
                            }
                            doc_targets.into_iter().any(|(path, fp, state)| {
                                match probe_file(&path, fp.as_ref()) {
                                    DiskProbe::Unchanged => state != ExternalFileState::InSync,
                                    DiskProbe::Deleted => state != ExternalFileState::DeletedOnDisk,
                                    DiskProbe::Modified { .. }
                                    | DiskProbe::MetadataOnlyChanged(_)
                                    | DiskProbe::Unreadable => true,
                                }
                            })
                        })
                        .await;
                    if !any_changed {
                        continue;
                    }
                    let updated = window_handle.update(cx, |_, window, cx| {
                        weak_shell.update(cx, |shell, cx| {
                            shell.check_external_file_changes(window, cx);
                        })
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        #[cfg(not(test))]
        {
            if let Some(last_project) = shell.settings_store.settings().last_project.clone() {
                shell.open_project_path_with_source(last_project, "startup", window, cx);
            }
            let needs_telemetry_consent = shell.settings_store.settings().send_analytics.is_none()
                || shell.settings_store.settings().send_crash_reports.is_none();
            if needs_telemetry_consent {
                let weak_shell = cx.entity().downgrade();
                window.defer(cx, move |window, cx| {
                    let _ = weak_shell.update(cx, |shell, cx| {
                        shell.open_telemetry_consent_dialog(window, cx);
                    });
                });
            } else {
                shell.track_labs_opened(window);
            }
        }
        shell
    }

    pub(crate) fn track_labs_opened(&mut self, window: &Window) {
        if self.labs_opened_tracked || !alchitry_analytics::is_analytics_enabled() {
            return;
        }
        self.labs_opened_tracked = true;
        let settings = self.settings_store.settings();
        let bounds = window.bounds();
        let window_size = format!(
            "{}x{}",
            f32::from(bounds.size.width).round() as i32,
            f32::from(bounds.size.height).round() as i32
        );
        let theme = match settings.theme {
            ThemeMode::Dark => "dark",
            ThemeMode::Light => "light",
        };
        alchitry_analytics::track_event(
            "alchitry_labs_opened",
            alchitry_analytics::Props::new()
                .with("uiScale", settings.ui_scale)
                .with("windowSize", window_size)
                .with("theme", theme),
        );
    }

    pub(super) fn dialog_modal_blocked(&self) -> bool {
        self.dialog_window.is_some() || self.dialog_window_pending || self.external_tool_running
    }

    pub(crate) fn notify_panels(&self, cx: &mut Context<Self>) {
        self.project_panel.update(cx, |_, cx| cx.notify());
        for entry in &self.editor_panels {
            entry.panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        self.empty_editor_panel.update(cx, |_, cx| cx.notify());
        self.summary_panel.update(cx, |_, cx| cx.notify());
        self.output_panel.update(cx, |_, cx| cx.notify());
        self.git_panel.update(cx, |_, cx| cx.notify());
        self.search_panel.update(cx, |_, cx| cx.notify());
        for panel in &self.serial_terminals {
            panel.update(cx, |_, cx| cx.notify());
        }
        for panel in &self.register_interfaces {
            panel.update(cx, |_, cx| cx.notify());
        }
        for panel in &self.hardware_debuggers {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        for panel in &self.simulation_panels {
            panel.update(cx, |panel, cx| panel.on_simulation_updated(cx));
        }
        for panel in &self.board_simulations {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        for panel in &self.sv_preview_panels {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        for panel in &self.pin_planners {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        for panel in &self.timing_panels {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
    }

    /// Targeted notification for live text edits in `file`, avoiding unnecessary
    /// re-renders of unrelated panels (output log, waveform viewers, board sim,
    /// other editor tabs, etc.) on every keystroke.
    pub(crate) fn notify_panels_for_document_edit(&self, file: FileId, cx: &mut Context<Self>) {
        self.project_panel.update(cx, |_, cx| cx.notify());
        for entry in &self.editor_panels {
            if entry.panel.read(cx).file == file {
                entry.panel.update(cx, |panel, cx| {
                    panel.notify_tab_group(cx);
                    cx.notify();
                });
            }
        }
        for panel in &self.hardware_debuggers {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        for panel in &self.sv_preview_panels {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
        for panel in &self.pin_planners {
            panel.update(cx, |panel, cx| {
                panel.notify_tab_group(cx);
                cx.notify();
            });
        }
    }
}

impl Render for WorkspaceShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (sim_run_id, sim_test_count) = {
            let sim = self.shared.simulation.borrow();
            (sim.run_id, sim.tests.len())
        };
        let active_file = *self.shared.active_file.borrow();
        let active_doc_revision = active_file
            .and_then(|id| {
                self.shared
                    .documents
                    .borrow()
                    .get(id)
                    .map(|doc| doc.revision)
            })
            .unwrap_or(0);
        let cache_key = ProjectPanelCacheKey {
            active_file,
            active_doc_revision,
            hierarchy_revision: self.shared.hierarchy_revision.get(),
            generation: self.shared.generation.get(),
            project_revision: self.project_revision,
            diagnostic_count: self.shared.diagnostics.borrow().len(),
            sim_run_id,
            sim_test_count,
            external_state_revision: self.shared.documents.borrow().external_state_revision(),
        };
        let project_panel_changed = self.project_panel_cache_key != Some(cache_key);
        self.project_panel_cache_key = Some(cache_key);
        let project_panel = if project_panel_changed {
            self.project_panel.clone().into_any_element()
        } else {
            self.project_panel
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element()
        };
        let dock_area = self
            .dock_area
            .clone()
            .cached(StyleRefinement::default().size_full());
        let output_dock_area = self
            .output_dock_area
            .clone()
            .cached(StyleRefinement::default().size_full());
        let body = self.render_active_dialog(cx).unwrap_or_else(|| {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(
                    v_resizable("workspace-vertical")
                        .with_state(&self.vertical_resizable)
                        .with_handle_appearance(sash_handle_appearance())
                        .child(
                            resizable_panel().child(
                                h_resizable("workspace-horizontal")
                                    .with_state(&self.horizontal_resizable)
                                    .with_handle_appearance(sash_handle_appearance())
                                    .child(
                                        resizable_panel()
                                            .size(px(self
                                                .workspace_layout
                                                .project_panel_width
                                                .unwrap_or(260.)))
                                            .fixed()
                                            .child(project_panel),
                                    )
                                    .child(resizable_panel().child(dock_area)),
                            ),
                        )
                        .child(
                            resizable_panel()
                                .size(px(self
                                    .workspace_layout
                                    .output_panel_height
                                    .unwrap_or(220.)))
                                .child(output_dock_area),
                        ),
                )
                .into_any_element()
        });

        let (top, right, bottom, left) = match window.window_decorations() {
            Decorations::Client { tiling } => (
                if tiling.top { px(0.) } else { px(-1.) },
                if tiling.right { px(0.) } else { px(-1.) },
                if tiling.bottom { px(0.) } else { px(-1.) },
                if tiling.left { px(0.) } else { px(-1.) },
            ),
            _ => (px(0.), px(0.), px(0.), px(0.)),
        };
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        let dialog_modal_blocked = self.dialog_modal_blocked();
        let shell_for_mouse_nav = cx.entity().downgrade();
        let mouse_nav_listener = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let shell = shell_for_mouse_nav.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let MouseButton::Navigate(direction) = event.button else {
                        return;
                    };
                    let Some(shell) = shell.upgrade() else {
                        return;
                    };
                    if !shell.read(cx).can_handle_mouse_navigation(cx) {
                        return;
                    }
                    cx.stop_propagation();
                    shell.update(cx, |shell, cx| match direction {
                        NavigationDirection::Back => shell.navigate_back(window, cx),
                        NavigationDirection::Forward => shell.navigate_forward(window, cx),
                    });
                });
            },
        )
        .absolute()
        .size_0();
        self.bind_actions(
            div()
                .absolute()
                .top(top)
                .right(right)
                .bottom(bottom)
                .left(left)
                .flex()
                .flex_col()
                .bg(cx.theme().background)
                .text_color(cx.theme().foreground)
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right),
            cx,
        )
        .child(mouse_nav_listener)
        .child(self.render_titlebar(cx))
        .child(body)
        .child(self.render_status_bar(window, cx))
        .child(self.command_palette.clone())
        .children(self.render_references_overlay(window, cx))
        .when(dialog_modal_blocked, |this| {
            this.child(modal_backdrop(
                radii,
                cx,
                cx.listener(|this, _, _, cx| {
                    if let Some(dialog_window) = this.dialog_window {
                        let _ = dialog_window.update(cx, |_, window, _| window.activate_window());
                    }
                }),
            ))
        })
    }
}

pub(crate) fn saved_window_bounds(bounds: WindowBounds) -> SavedWindowBounds {
    let (mode, bounds) = match bounds {
        WindowBounds::Windowed(bounds) => (SavedWindowMode::Windowed, bounds),
        WindowBounds::Maximized(bounds) => (SavedWindowMode::Maximized, bounds),
        WindowBounds::Fullscreen(bounds) => (SavedWindowMode::Fullscreen, bounds),
    };
    SavedWindowBounds {
        mode,
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        width: f32::from(bounds.size.width),
        height: f32::from(bounds.size.height),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LaunchConfig {
    pub(crate) mode: Option<crate::services::settings::AppWindowMode>,
    pub(crate) initial_bin: Option<std::path::PathBuf>,
}

impl LaunchConfig {
    pub(crate) fn from_args<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        use crate::services::settings::AppWindowMode;

        let mut config = Self::default();
        for arg in args {
            let os = arg.as_ref();
            if let Some(flag) = os.to_str() {
                match flag {
                    "--loader" => {
                        config.mode = Some(AppWindowMode::Loader);
                        continue;
                    }
                    "--labs" => {
                        config.mode = Some(AppWindowMode::Labs);
                        continue;
                    }
                    _ => {}
                }
            }
            let path = std::path::PathBuf::from(os);
            match path.extension().and_then(|ext| ext.to_str()) {
                Some(ext) if ext.eq_ignore_ascii_case("bin") || ext.eq_ignore_ascii_case("bit") => {
                    config.mode = Some(AppWindowMode::Loader);
                    config.initial_bin = Some(path);
                }
                Some(ext) if ext.eq_ignore_ascii_case("alp") => {
                    config.mode = Some(AppWindowMode::Labs);
                }
                _ => {}
            }
        }
        config
    }
}

pub(crate) fn open_labs_window(
    saved_settings: &crate::services::settings::ToolSettings,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<WorkspaceShell>)>> {
    let mut window_options = TitleBar::window_options();
    window_options.window_min_size = Some(Size::new(px(800.), px(600.)));
    let saved_window = saved_settings
        .last_project
        .as_deref()
        .and_then(std::path::Path::parent)
        .and_then(|root| load_project_workspace(root).ok().flatten())
        .and_then(|workspace| workspace.layout.window);
    if let Some(saved) = saved_window {
        let bounds = Bounds::new(
            point(px(saved.x), px(saved.y)),
            Size::new(px(saved.width), px(saved.height)),
        );
        let visible = cx.displays().iter().any(|display| {
            let intersection = bounds.intersect(&display.bounds());
            intersection.size.width > px(0.) && intersection.size.height > px(0.)
        });
        if saved.width >= 800. && saved.height >= 600. && visible {
            window_options.window_bounds = Some(match saved.mode {
                SavedWindowMode::Windowed => WindowBounds::Windowed(bounds),
                SavedWindowMode::Maximized => WindowBounds::Maximized(bounds),
                SavedWindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
            });
        }
    }
    open_window(window_options, cx, |window, cx| {
        let shell = cx.new(|cx| WorkspaceShell::new(window, cx));
        let weak_shell = shell.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak_shell
                .update(cx, |shell, cx| shell.request_close(window, cx))
                .unwrap_or(true)
        });
        shell
    })
}

pub(crate) fn run(saved_settings: SettingsStore, launch: LaunchConfig) {
    use crate::services::settings::AppWindowMode;

    application()
        .with_assets(crate::theme::LabsAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            BoardConnections::init(cx);
            crate::theme::LabsTheme::from_settings(saved_settings.settings()).apply(cx);
            apply_keybindings(
                saved_settings.settings().keymap,
                &saved_settings.settings().shortcuts,
                cx,
            );

            let mode = launch.mode.unwrap_or(saved_settings.settings().window_mode);
            match mode {
                AppWindowMode::Labs => {
                    crate::windows::warm_component_catalog();
                    std::thread::Builder::new()
                        .name("alchitry-primitive-sv-warm".to_owned())
                        .spawn(alchitry_project::warm_primitive_sv_cache)
                        .ok();
                    open_labs_window(saved_settings.settings(), cx).detach_and_log_err(cx);
                }
                AppWindowMode::Loader => {
                    crate::windows::open_loader_window(
                        saved_settings.settings(),
                        launch.initial_bin,
                        cx,
                    )
                    .detach_and_log_err(cx);
                }
            }
        });
}
