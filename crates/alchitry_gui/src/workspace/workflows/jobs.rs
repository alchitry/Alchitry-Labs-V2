use std::path::{Path, PathBuf};
#[cfg(not(test))]
use std::time::Duration;

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::{
    Artix7Backend, BitstreamStatus, BuildConfig, BuildTimingStrategy, Ice40Backend,
    bitstream_status, board_bitstream_path, read_build_timing_meta, vivado_open_checkpoint_command,
};
use alchitry_sim::Simulator;

use crate::{
    panels::simulation::SimulationRunState,
    services::{
        jobs::{
            BUILD_FAILED, JobEvent, JobHandle, LoadEvent, LoadFailureKind, LoadTarget,
            SimulationJobConfig, build_completed_status,
        },
        settings::{FailedTimingLoadBehavior, StaleBuildBehavior},
    },
    ui::{FailedTimingChoice, FailedTimingPrompt, StaleBuildChoice, StaleBuildPrompt},
};
use gpui_kit::{Context, Window, component::dock::PanelId};

use crate::workspace::BuildState;
use crate::workspace::WorkspaceShell;
use crate::workspace::load_status::LoadUiState;

impl WorkspaceShell {
    pub(in crate::workspace) fn focus_output_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let output_id = PanelId::from(self.output_panel.entity_id());
        self.output_dock_area.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
    }

    pub(in crate::workspace) fn focus_summary_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let summary_id = PanelId::from(self.summary_panel.entity_id());
        self.output_dock_area.update(cx, |area, cx| {
            area.select_panel(summary_id, window, cx);
        });
        let focus_handle = self.summary_panel.read(cx).focus_handle.clone();
        focus_handle.focus(window, cx);
    }

    pub(crate) fn start_build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_build_with_options(None, None, None, window, cx);
    }

    pub(crate) fn start_high_effort_build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_build_with_options(
            None,
            Some(BuildTimingStrategy::HighEffort),
            None,
            window,
            cx,
        );
    }

    pub(crate) fn start_nextpnr_retry_seed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nextpnr_seed_counter = self.nextpnr_seed_counter.wrapping_add(1);
        let seed = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64)
            .unwrap_or(1)
            .wrapping_add(self.nextpnr_seed_counter))
            % 999_999
            + 1;
        self.start_build_with_options(None, None, Some(seed), window, cx);
    }

    pub(crate) fn open_vivado_checkpoint(&mut self, checkpoint: &Path, cx: &mut Context<Self>) {
        if !checkpoint.is_file() {
            *self.shared.status.borrow_mut() =
                format!("Vivado checkpoint not found: {}", checkpoint.display());
            cx.notify();
            return;
        }
        let configured_vivado = self.settings_store.settings().to_build_config().vivado_path;
        match vivado_open_checkpoint_command(configured_vivado.as_deref(), checkpoint) {
            Ok(mut cmd) => {
                cmd.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                match cmd.spawn() {
                    Ok(_) => {
                        *self.shared.status.borrow_mut() =
                            format!("Opening {} in Vivado…", checkpoint.display());
                    }
                    Err(error) => {
                        *self.shared.status.borrow_mut() =
                            format!("Could not launch Vivado: {error}");
                    }
                }
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not locate Vivado: {error}");
            }
        }
        cx.notify();
    }

    pub(crate) fn open_external_report_file(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !path.is_file() {
            *self.shared.status.borrow_mut() = format!("Report file not found: {}", path.display());
            cx.notify();
            return;
        }
        let existing_id = self
            .shared
            .documents
            .borrow()
            .iter()
            .find(|doc| doc.path == path)
            .map(|doc| doc.id);
        if let Some(file_id) = existing_id {
            self.open_file(file_id, window, cx);
            return;
        }
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let file_id = self
                    .shared
                    .documents
                    .borrow_mut()
                    .open_read_only(path.to_path_buf(), text);
                self.open_file(file_id, window, cx);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not read report file: {error}");
                cx.notify();
            }
        }
    }

    fn start_build_with_options(
        &mut self,
        load_after: Option<LoadTarget>,
        strategy_override: Option<BuildTimingStrategy>,
        nextpnr_seed: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() = "A job is already running.".to_owned();
            cx.notify();
            return;
        }
        self.with_unsaved_confirmation(
            "run the build".to_owned(),
            false,
            window,
            cx,
            move |shell, window, cx| {
                let Some((project, board)) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| (session.info.path.clone(), session.info.board))
                else {
                    *shell.shared.status.borrow_mut() =
                        "Open a project before building.".to_owned();
                    cx.notify();
                    return;
                };
                if shell.active_job.is_some() {
                    *shell.shared.status.borrow_mut() = "A job is already running.".to_owned();
                    cx.notify();
                    return;
                }
                let mut config = shell.settings_store.settings().to_build_config();
                if let Some(strategy) = strategy_override {
                    config.timing_strategy = strategy;
                }
                config.nextpnr_seed = nextpnr_seed;
                let library = shell.settings_store.settings().component_library();
                let board_name = board.map_or("Unknown", Board::name);
                let toolchain = build_toolchain_name(board, &config);
                alchitry_analytics::track_event(
                    "build_project",
                    alchitry_analytics::Props::new()
                        .with("board", board_name)
                        .with("toolchain", toolchain),
                );
                alchitry_analytics::add_breadcrumb(
                    "build",
                    format!("Started build ({board_name}, {toolchain})"),
                );
                shell.focus_output_panel(window, cx);
                *shell.shared.timing_highlight.borrow_mut() = None;
                *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
                shell.pending_load_after_build = load_after;
                #[cfg(test)]
                let job = if let Some(hook) = shell.test_build_hook.clone() {
                    hook.borrow_mut()()
                } else {
                    JobHandle::build(project, config, library)
                };
                #[cfg(not(test))]
                let job = JobHandle::build(project, config, library);
                let job_title = if strategy_override == Some(BuildTimingStrategy::HighEffort) {
                    "Building project (High Effort)"
                } else if let Some(seed) = nextpnr_seed {
                    let _ = seed;
                    "Building project (new seed)"
                } else {
                    "Building project"
                };
                shell.launch_job(job, job_title, window, cx);
            },
        );
    }

    pub(in crate::workspace) fn start_build_and_load(
        &mut self,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_build_with_options(Some(target), None, None, window, cx);
    }

    pub(in crate::workspace) fn start_simulation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let simulator = self.shared.simulation.borrow().preferred_simulator;
        self.start_simulation_with_config(
            SimulationJobConfig::all().with_simulator(simulator),
            window,
            cx,
        );
    }

    pub(in crate::workspace) fn start_interactive_simulation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focus_existing_board_simulation_panel(window, cx) {
            return;
        }
        self.with_unsaved_confirmation(
            "launch the interactive simulator".to_owned(),
            false,
            window,
            cx,
            |shell, window, cx| {
                let Some((project, board)) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| (session.info.path.clone(), session.info.board))
                else {
                    *shell.shared.status.borrow_mut() =
                        "Open a project before launching the interactive simulator.".to_owned();
                    cx.notify();
                    return;
                };
                let library = shell.settings_store.settings().component_library();
                let simulator = shell
                    .shared
                    .simulation
                    .borrow()
                    .preferred_simulator
                    .unwrap_or(Simulator::Icarus);
                let board_name = board.map_or("Unknown", Board::name);
                let sim_name = simulator_name(Some(simulator));
                alchitry_analytics::track_event(
                    "simulate_project",
                    alchitry_analytics::Props::new()
                        .with("board", board_name)
                        .with("simulator", sim_name),
                );
                alchitry_analytics::add_breadcrumb(
                    "simulation",
                    format!("Started interactive simulation ({board_name}, {sim_name})"),
                );
                shell.open_board_simulation_panel(project, board, library, simulator, window, cx);
            },
        );
    }

    pub(crate) fn start_simulation_with_config(
        &mut self,
        config: SimulationJobConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() = "A job is already running.".to_owned();
            cx.notify();
            return;
        }
        self.with_unsaved_confirmation(
            "run simulation".to_owned(),
            false,
            window,
            cx,
            move |shell, window, cx| {
                let Some((project, board)) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| (session.info.path.clone(), session.info.board))
                else {
                    *shell.shared.status.borrow_mut() =
                        "Open a project before simulating.".to_owned();
                    cx.notify();
                    return;
                };
                let library = shell.settings_store.settings().component_library();
                let board_name = board.map_or("Unknown", Board::name);
                let sim_name = simulator_name(config.simulator);
                alchitry_analytics::track_event(
                    "run_simulation",
                    alchitry_analytics::Props::new()
                        .with("board", board_name)
                        .with("simulator", sim_name),
                );
                alchitry_analytics::add_breadcrumb(
                    "simulation",
                    format!("Started testbench simulation ({board_name}, {sim_name})"),
                );
                let title = config.status_title();
                shell
                    .shared
                    .simulation
                    .borrow_mut()
                    .begin_run(config.clone());
                shell.open_simulation_panel(window, cx);
                shell.active_job_is_simulation = true;
                #[cfg(test)]
                let job = if let Some(hook) = shell.test_simulation_hook.clone() {
                    (hook.borrow_mut())(config)
                } else {
                    JobHandle::simulation(project, config, library)
                };
                #[cfg(not(test))]
                let job = JobHandle::simulation(project, config, library);
                shell.launch_job(job, &title, window, cx);
            },
        );
    }

    pub(in crate::workspace) fn start_load(
        &mut self,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_load_inner(target, true, window, cx);
    }

    fn start_load_without_stale_check(
        &mut self,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_load_inner(target, false, window, cx);
    }

    fn start_load_inner(
        &mut self,
        target: LoadTarget,
        check_stale: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() = "A job is already running.".to_owned();
            cx.notify();
            return;
        }
        let operation = match target {
            LoadTarget::Ram => "load to RAM",
            LoadTarget::Flash => "load to flash",
            LoadTarget::Erase => "erase flash",
        };
        self.with_unsaved_confirmation(
            operation.to_owned(),
            false,
            window,
            cx,
            move |shell, window, cx| {
                let Some(info) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| session.info.clone())
                else {
                    *shell.shared.status.borrow_mut() = "Open a project before loading.".to_owned();
                    cx.notify();
                    return;
                };
                if check_stale
                    && target != LoadTarget::Erase
                    && let Some(board) = info.board
                    && !(target == LoadTarget::Ram && board.family() == FpgaFamily::Ice40)
                {
                    let build_dir = info
                        .path
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join("build");
                    if bitstream_status(&info, &build_dir) == BitstreamStatus::Stale {
                        match shell.settings_store.settings().stale_build_behavior {
                            StaleBuildBehavior::Rebuild => {
                                shell.start_build_and_load(target, window, cx);
                                return;
                            }
                            StaleBuildBehavior::Skip => {}
                            StaleBuildBehavior::Ask => {
                                let bitstream_name = board_bitstream_path(&build_dir, board)
                                    .file_name()
                                    .map(|name| name.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| "bitstream".to_owned());
                                let project_revision = shell.project_revision;
                                shell.open_stale_build_dialog(
                                    "Built file is stale",
                                    StaleBuildPrompt::new(format!(
                                        "The built file ({bitstream_name}) is older than the project files. Would you like to rebuild the project before loading, or load the stale file?"
                                    )),
                                    window,
                                    cx,
                                    move |shell, choice, remember, window, cx| {
                                        if shell.project_revision != project_revision
                                            || shell.active_job.is_some()
                                        {
                                            return;
                                        }
                                        match choice {
                                            StaleBuildChoice::Rebuild => {
                                                if remember
                                                    && let Err(error) = shell
                                                        .settings_store
                                                        .set_stale_build_behavior(
                                                            StaleBuildBehavior::Rebuild,
                                                        )
                                                {
                                                    *shell.shared.status.borrow_mut() = format!(
                                                        "Could not save stale build setting: {error}"
                                                    );
                                                }
                                                shell.start_build_and_load(target, window, cx);
                                            }
                                            StaleBuildChoice::Skip => {
                                                if remember
                                                    && let Err(error) = shell
                                                        .settings_store
                                                        .set_stale_build_behavior(
                                                            StaleBuildBehavior::Skip,
                                                        )
                                                {
                                                    *shell.shared.status.borrow_mut() = format!(
                                                        "Could not save stale build setting: {error}"
                                                    );
                                                }
                                                shell.check_failed_timing_then_load(
                                                    info.path,
                                                    Some(board),
                                                    target,
                                                    window,
                                                    cx,
                                                );
                                            }
                                            StaleBuildChoice::Cancel => {}
                                        }
                                    },
                                );
                                return;
                            }
                        }
                    }
                }
                shell.check_failed_timing_then_load(info.path, info.board, target, window, cx);
            },
        );
    }

    fn failed_timing_details_for_load(
        &self,
        project_path: &Path,
        board: Option<Board>,
    ) -> Option<String> {
        let build_dir = project_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build");
        if let Some(board) = board
            && let Some(meta) = read_build_timing_meta(&build_dir, board)
        {
            let meta_failed = meta.status == alchitry_build::TimingStatus::Failed
                || meta.wns_ns.is_some_and(|v| v < 0.0)
                || meta.whs_ns.is_some_and(|v| v < 0.0)
                || meta.failing_endpoints.is_some_and(|n| n > 0);
            if meta_failed {
                let mut parts = Vec::new();
                if let Some(wns) = meta.wns_ns {
                    parts.push(format!("WNS {wns:+.3} ns"));
                }
                if let Some(whs) = meta.whs_ns
                    && whs < 0.0
                {
                    parts.push(format!("WHS {whs:+.3} ns"));
                }
                if let Some(failing) = meta.failing_endpoints
                    && failing > 0
                {
                    parts.push(format!("{failing} failing endpoints"));
                }
                return Some(if parts.is_empty() {
                    "Timing constraints were not met.".to_owned()
                } else {
                    parts.join(" · ")
                });
            }
            return None;
        }
        let last_build = self.shared.last_build.borrow();
        let timing = match last_build.as_ref() {
            Some(BuildState::Succeeded { timing, .. })
            | Some(BuildState::Previous { timing, .. }) => timing.as_ref(),
            _ => None,
        }?;
        if !timing.is_failed() {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(wns) = timing.wns_ns {
            parts.push(format!("WNS {wns:+.3} ns"));
        }
        if let Some(whs) = timing.whs_ns()
            && whs < 0.0
        {
            parts.push(format!("WHS {whs:+.3} ns"));
        }
        let failing = timing.total_failing_endpoints();
        if failing > 0 {
            parts.push(format!("{failing} failing endpoints"));
        }
        Some(if parts.is_empty() {
            "Timing constraints were not met.".to_owned()
        } else {
            parts.join(" · ")
        })
    }

    fn check_failed_timing_then_load(
        &mut self,
        project_path: PathBuf,
        board: Option<Board>,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if target == LoadTarget::Erase {
            self.begin_load_job(project_path, board, target, window, cx);
            return;
        }
        let Some(details) = self.failed_timing_details_for_load(&project_path, board) else {
            self.begin_load_job(project_path, board, target, window, cx);
            return;
        };
        match self.settings_store.settings().failed_timing_load_behavior {
            FailedTimingLoadBehavior::Load => {
                self.begin_load_job(project_path, board, target, window, cx);
            }
            FailedTimingLoadBehavior::Block => {
                *self.shared.status.borrow_mut() =
                    "Load blocked: bitstream failed timing closure. Inspect the Timing Analyzer."
                        .to_owned();
                self.open_timing_panel(window, cx);
                cx.notify();
            }
            FailedTimingLoadBehavior::Ask => {
                let project_revision = self.project_revision;
                self.open_failed_timing_dialog(
                    "Bitstream failed timing",
                    FailedTimingPrompt::new(
                        "This bitstream failed timing closure and may behave unpredictably or fail to work on hardware. Would you like to load it anyway, or inspect the timing report?",
                        Some(details),
                    ),
                    window,
                    cx,
                    move |shell, choice, remember, window, cx| {
                        if shell.project_revision != project_revision || shell.active_job.is_some()
                        {
                            return;
                        }
                        match choice {
                            FailedTimingChoice::LoadAnyway => {
                                if remember
                                    && let Err(error) = shell
                                        .settings_store
                                        .set_failed_timing_load_behavior(
                                            FailedTimingLoadBehavior::Load,
                                        )
                                {
                                    *shell.shared.status.borrow_mut() = format!(
                                        "Could not save failed-timing setting: {error}"
                                    );
                                }
                                shell.begin_load_job(project_path, board, target, window, cx);
                            }
                            FailedTimingChoice::InspectTiming => {
                                if remember
                                    && let Err(error) = shell
                                        .settings_store
                                        .set_failed_timing_load_behavior(
                                            FailedTimingLoadBehavior::Block,
                                        )
                                {
                                    *shell.shared.status.borrow_mut() = format!(
                                        "Could not save failed-timing setting: {error}"
                                    );
                                }
                                shell.open_timing_panel(window, cx);
                            }
                            FailedTimingChoice::Cancel => {}
                        }
                    },
                );
            }
        }
    }

    fn pause_serial_panels_for_load(&mut self, cx: &mut Context<Self>) {
        for panel in &self.serial_terminals {
            panel.update(cx, |panel, cx| {
                panel.pause_for_load(cx);
            });
        }
        for panel in &self.register_interfaces {
            panel.update(cx, |panel, cx| {
                panel.pause_for_load(cx);
            });
        }
        for panel in &self.hardware_debuggers {
            panel.update(cx, |panel, cx| {
                panel.pause_for_load(cx);
            });
        }
    }

    fn resume_serial_panels_after_load(&mut self, cx: &mut Context<Self>) {
        for panel in &self.serial_terminals {
            panel.update(cx, |panel, cx| {
                panel.resume_after_load(cx);
            });
        }
        for panel in &self.register_interfaces {
            panel.update(cx, |panel, cx| {
                panel.resume_after_load(cx);
            });
        }
        for panel in &self.hardware_debuggers {
            panel.update(cx, |panel, cx| {
                panel.resume_after_load(cx);
            });
        }
    }

    fn begin_load_job(
        &mut self,
        project: PathBuf,
        board: Option<Board>,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.board_picker_open = false;
        self.backend_picker_open = false;
        self.load_status = Some(LoadUiState::new_starting(board, target));
        self.pause_serial_panels_for_load(cx);
        let board_name = board.map_or("Unknown", Board::name);
        let event_name = match target {
            LoadTarget::Flash => "load_flash",
            LoadTarget::Ram => "load_ram",
            LoadTarget::Erase => "erase_board",
        };
        alchitry_analytics::track_event(
            event_name,
            alchitry_analytics::Props::new()
                .with("board", board_name)
                .with("source", "labs"),
        );
        alchitry_analytics::add_breadcrumb("board", format!("{event_name} ({board_name})"));
        let connections = self.board_connections.read(cx).handle();
        #[cfg(test)]
        let job = if let Some(hook) = self.test_load_hook.clone() {
            hook.borrow_mut()(target)
        } else {
            JobHandle::load(project, target, connections)
        };
        #[cfg(not(test))]
        let job = JobHandle::load(project, target, connections);
        self.launch_load_job(job, window, cx);
    }

    pub(crate) fn launch_load_job(
        &mut self,
        job: JobHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pause_serial_panels_for_load(cx);
        self.active_job_is_build = false;
        self.active_job_is_load = true;
        self.active_job_is_simulation = false;
        let id = job.control.id;
        self.active_job = Some(job.control);
        let events = job.events;
        cx.spawn_in(window, async move |shell, cx| {
            let mut saw_terminal = false;
            while let Ok(event) = events.recv().await {
                let finished = matches!(
                    event,
                    JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
                );
                let _ = shell.update_in(cx, |shell, window, cx| {
                    shell.handle_job_event(id, event, window, cx)
                });
                if finished {
                    saw_terminal = true;
                    break;
                }
            }
            if !saw_terminal {
                let _ = shell.update_in(cx, |shell, window, cx| {
                    shell.handle_job_event(
                        id,
                        JobEvent::Failed("Background job terminated unexpectedly.".to_owned()),
                        window,
                        cx,
                    );
                });
            }
        })
        .detach();
        #[cfg(not(test))]
        {
            self.load_animation_task = Some(cx.spawn_in(window, async move |shell, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    let keep_going = shell
                        .update(cx, |shell, cx| {
                            let Some(load) = shell.load_status.as_mut() else {
                                return false;
                            };
                            if !load.is_running() {
                                return false;
                            }
                            load.advance_animation(0.035);
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    pub(crate) fn launch_job(
        &mut self,
        job: JobHandle,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        *self.shared.job_output.borrow_mut() = Vec::new();
        *self.shared.status.borrow_mut() = title.to_owned();
        self.active_job_is_build = matches!(
            self.shared.last_build.borrow().as_ref(),
            Some(BuildState::Running)
        );
        self.active_job_is_load = false;
        let id = job.control.id;
        self.active_job = Some(job.control);
        let events = job.events;
        cx.spawn_in(window, async move |shell, cx| {
            let mut saw_terminal = false;
            while let Ok(event) = events.recv().await {
                let finished = matches!(
                    event,
                    JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
                );
                let _ = shell.update_in(cx, |shell, window, cx| {
                    shell.handle_job_event(id, event, window, cx)
                });
                if finished {
                    saw_terminal = true;
                    break;
                }
            }
            if !saw_terminal {
                let _ = shell.update_in(cx, |shell, window, cx| {
                    shell.handle_job_event(
                        id,
                        JobEvent::Failed("Background job terminated unexpectedly.".to_owned()),
                        window,
                        cx,
                    );
                });
            }
        })
        .detach();
        self.notify_panels(cx);
        cx.notify();
    }

    pub(crate) fn cancel_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.active_job {
            job.cancel();
            if !self.active_job_is_load {
                *self.shared.status.borrow_mut() = "Cancelling job…".to_owned();
                self.notify_panels(cx);
            }
            cx.notify();
        }
    }

    fn handle_job_event(
        &mut self,
        id: u64,
        event: JobEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.active_job.as_ref().is_some_and(|job| job.id == id) {
            return;
        }
        let terminal = matches!(
            event,
            JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
        );
        let is_output_only = matches!(event, JobEvent::Output(_));
        let is_status_or_load = matches!(event, JobEvent::Status(_) | JobEvent::Load(_));
        let is_test_report = matches!(event, JobEvent::TestReport(_));
        let is_load = self.active_job_is_load;
        let is_simulation = self.active_job_is_simulation;
        let mut follow_up_load: Option<LoadTarget> = None;

        match event {
            JobEvent::Output(output) => {
                if is_simulation {
                    self.shared
                        .simulation
                        .borrow_mut()
                        .run_log
                        .extend(output.lines().map(str::to_owned));
                }
                self.append_job_output(&output);
            }
            JobEvent::Status(status) => {
                *self.shared.status.borrow_mut() = status;
            }
            JobEvent::Load(load_event) => {
                if let Some(load) = self.load_status.as_mut() {
                    load.apply_event(load_event);
                } else {
                    let mut state = LoadUiState::new_starting(None, LoadTarget::Flash);
                    state.apply_event(load_event);
                    self.load_status = Some(state);
                }
            }
            JobEvent::TestReport(report) => {
                self.append_job_output(&format!(
                    "{} · {} · {:?}",
                    report.file.display(),
                    report.name,
                    report.status
                ));
                if let Some(message) = &report.message {
                    self.append_job_output(message);
                }
                if let Some(traceback) = &report.traceback {
                    self.append_job_output(traceback);
                }
                self.append_job_output(&report.output);
                self.shared.simulation.borrow_mut().push_report(report);
            }
            JobEvent::BuildReport {
                timing,
                utilization,
            } => {
                if matches!(
                    self.shared.last_build.borrow().as_ref(),
                    Some(BuildState::Running)
                ) {
                    *self.shared.last_build.borrow_mut() = Some(BuildState::Succeeded {
                        timing: timing.map(|summary| *summary),
                        utilization,
                    });
                }
            }
            JobEvent::Finished { message, success } => {
                if is_load {
                    if let Some(load) = self.load_status.as_mut()
                        && load.is_running()
                    {
                        if success {
                            load.apply_event(LoadEvent::Succeeded {
                                message: message.clone(),
                            });
                        } else {
                            load.apply_event(LoadEvent::Failed {
                                kind: LoadFailureKind::Other,
                                title: "Load failed".to_owned(),
                                summary: message.clone(),
                                detail: None,
                            });
                        }
                    }
                    self.load_animation_task = None;
                    self.active_job = None;
                    self.active_job_is_build = false;
                    self.active_job_is_load = false;
                    self.active_job_is_simulation = false;
                } else {
                    let is_build = self.active_job_is_build;
                    if is_simulation {
                        self.shared.simulation.borrow_mut().run_state =
                            SimulationRunState::Finished {
                                summary: message.clone(),
                                success,
                            };
                    }
                    if matches!(
                        self.shared.last_build.borrow().as_ref(),
                        Some(BuildState::Running)
                    ) {
                        *self.shared.last_build.borrow_mut() = Some(if success {
                            BuildState::Succeeded {
                                timing: None,
                                utilization: None,
                            }
                        } else {
                            BuildState::Failed(message.clone())
                        });
                    }
                    self.append_job_output(&message);
                    if is_build {
                        let status = if success {
                            let last_build = self.shared.last_build.borrow();
                            let timing = match last_build.as_ref() {
                                Some(BuildState::Succeeded { timing, .. }) => timing.as_ref(),
                                _ => None,
                            };
                            build_completed_status(timing)
                        } else {
                            self.pending_load_after_build = None;
                            BUILD_FAILED
                        };
                        *self.shared.status.borrow_mut() = status.to_owned();
                    } else if success {
                        *self.shared.status.borrow_mut() = message.clone();
                    } else {
                        *self.shared.status.borrow_mut() =
                            format!("Job finished with failures: {message}");
                        self.pending_load_after_build = None;
                    }
                    if success && is_build {
                        self.focus_summary_panel(window, cx);
                        follow_up_load = self.pending_load_after_build.take();
                    }
                    self.active_job = None;
                    self.active_job_is_build = false;
                    self.active_job_is_load = false;
                    self.active_job_is_simulation = false;
                }
            }
            JobEvent::Failed(error) => {
                if is_load {
                    if let Some(load) = self.load_status.as_mut()
                        && load.is_running()
                    {
                        load.apply_event(LoadEvent::Failed {
                            kind: LoadFailureKind::Other,
                            title: "Load failed".to_owned(),
                            summary: error,
                            detail: None,
                        });
                    }
                    self.load_animation_task = None;
                    self.active_job = None;
                    self.active_job_is_build = false;
                    self.active_job_is_load = false;
                    self.active_job_is_simulation = false;
                } else {
                    let is_build = self.active_job_is_build;
                    if is_simulation {
                        self.shared.simulation.borrow_mut().run_state =
                            SimulationRunState::Failed(error.clone());
                    }
                    if matches!(
                        self.shared.last_build.borrow().as_ref(),
                        Some(BuildState::Running)
                    ) {
                        *self.shared.last_build.borrow_mut() =
                            Some(BuildState::Failed(error.clone()));
                    }
                    *self.shared.status.borrow_mut() = if is_build {
                        BUILD_FAILED.to_owned()
                    } else {
                        format!("Job failed: {error}")
                    };
                    self.append_job_output(&error);
                    self.pending_load_after_build = None;
                    self.active_job = None;
                    self.active_job_is_build = false;
                    self.active_job_is_load = false;
                    self.active_job_is_simulation = false;
                }
            }
            JobEvent::Cancelled => {
                if is_load {
                    if let Some(load) = self.load_status.as_mut()
                        && load.is_running()
                    {
                        load.apply_event(LoadEvent::Cancelled);
                    }
                    self.load_animation_task = None;
                    self.active_job = None;
                    self.active_job_is_build = false;
                    self.active_job_is_load = false;
                    self.active_job_is_simulation = false;
                } else {
                    if is_simulation {
                        self.shared.simulation.borrow_mut().run_state =
                            SimulationRunState::Cancelled;
                    }
                    if matches!(
                        self.shared.last_build.borrow().as_ref(),
                        Some(BuildState::Running)
                    ) {
                        *self.shared.last_build.borrow_mut() = Some(BuildState::Cancelled);
                    }
                    *self.shared.status.borrow_mut() = "Job cancelled.".to_owned();
                    self.append_job_output("Job cancelled.");
                    self.pending_load_after_build = None;
                    self.active_job = None;
                    self.active_job_is_build = false;
                    self.active_job_is_load = false;
                    self.active_job_is_simulation = false;
                }
            }
        }
        if terminal && self.external_tool_running {
            self.external_tool_running = false;
            window.activate_window();
        }
        if terminal && self.refresh_project_after_job {
            self.refresh_project_after_job = false;
            let status = self.shared.status.borrow().clone();
            self.refresh_project_preserving_overlays(window, cx, None);
            if !self
                .shared
                .status
                .borrow()
                .starts_with("Could not refresh project:")
            {
                *self.shared.status.borrow_mut() = status;
            }
        }
        if terminal && is_load {
            self.resume_serial_panels_after_load(cx);
        }
        if terminal && !is_load {
            for panel in self.hardware_debuggers.clone() {
                panel.update(cx, |panel, cx| {
                    panel.on_build_finished(cx);
                });
            }
        }
        if is_output_only {
            if !is_load {
                self.output_panel.update(cx, |_, cx| cx.notify());
                if is_simulation {
                    for panel in &self.simulation_panels {
                        panel.update(cx, |_, cx| cx.notify());
                    }
                }
            }
            return;
        }
        if is_status_or_load {
            cx.notify();
            return;
        }
        if is_test_report {
            self.output_panel.update(cx, |_, cx| cx.notify());
            for panel in &self.simulation_panels {
                panel.update(cx, |panel, cx| panel.on_simulation_updated(cx));
            }
            cx.notify();
            return;
        }
        if !is_load {
            self.notify_panels(cx);
        }
        if let Some(target) = follow_up_load {
            self.start_load_without_stale_check(target, window, cx);
        }
        cx.notify();
    }

    fn append_job_output(&mut self, output: &str) {
        let mut lines = self.shared.job_output.borrow_mut();
        lines.extend(output.lines().map(str::to_owned));
        if lines.len() > 2_000 {
            let excess = lines.len() - 2_000;
            lines.drain(0..excess);
        }
    }
}

fn build_toolchain_name(board: Option<Board>, config: &BuildConfig) -> &'static str {
    match board.map(Board::family) {
        Some(FpgaFamily::Artix7) => match config.artix7_backend {
            Artix7Backend::Vivado => "Vivado",
            Artix7Backend::OpenSource => "OpenXC7",
        },
        Some(FpgaFamily::Ice40) => match config.ice40_backend {
            Ice40Backend::IceCube => "IceCube2",
            Ice40Backend::OpenSource => "IceStorm",
        },
        None => "Unknown",
    }
}

fn simulator_name(simulator: Option<Simulator>) -> &'static str {
    match simulator {
        Some(Simulator::Icarus) => "Icarus",
        Some(Simulator::Verilator) => "Verilator",
        None => "Auto",
    }
}
