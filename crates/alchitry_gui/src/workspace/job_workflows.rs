use crate::jobs::{JobEvent, JobHandle, LoadTarget};
use gpui_kit::{Context, Window, component::dock::PanelId};

use super::shared::BuildState;
use super::shell::WorkspaceShell;

impl WorkspaceShell {
    pub(super) fn focus_output_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let output_id = PanelId::from(self.output_panel.entity_id());
        self.output_dock_area.update(cx, |area, cx| {
            area.select_panel(output_id, window, cx);
        });
    }

    fn focus_summary_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let summary_id = PanelId::from(self.summary_panel.entity_id());
        self.output_dock_area.update(cx, |area, cx| {
            area.select_panel(summary_id, window, cx);
        });
    }

    pub(super) fn start_build(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            |shell, window, cx| {
                let Some(project) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| session.info.path.clone())
                else {
                    *shell.shared.status.borrow_mut() =
                        "Open a project before building.".to_owned();
                    cx.notify();
                    return;
                };
                let config = shell.settings_store.settings().to_build_config();
                shell.focus_output_panel(window, cx);
                *shell.shared.last_build.borrow_mut() = Some(BuildState::Running);
                shell.launch_job(
                    JobHandle::build(project, config),
                    "Building project",
                    window,
                    cx,
                );
            },
        );
    }

    pub(super) fn start_simulation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
            |shell, window, cx| {
                let Some(project) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| session.info.path.clone())
                else {
                    *shell.shared.status.borrow_mut() =
                        "Open a project before simulating.".to_owned();
                    cx.notify();
                    return;
                };
                shell.focus_output_panel(window, cx);
                shell.launch_job(
                    JobHandle::simulation(project),
                    "Running simulations",
                    window,
                    cx,
                );
            },
        );
    }

    pub(super) fn start_load(
        &mut self,
        target: LoadTarget,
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
                let Some(project) = shell
                    .shared
                    .session
                    .borrow()
                    .as_ref()
                    .map(|session| session.info.path.clone())
                else {
                    *shell.shared.status.borrow_mut() = "Open a project before loading.".to_owned();
                    cx.notify();
                    return;
                };
                shell.focus_output_panel(window, cx);
                let title = match target {
                    LoadTarget::Ram => "Loading project to RAM",
                    LoadTarget::Flash => "Loading project to flash",
                    LoadTarget::Erase => "Erasing board flash",
                };
                shell.launch_job(JobHandle::load(project, target), title, window, cx);
            },
        );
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
        let id = job.control.id;
        self.active_job = Some(job.control);
        let events = job.events;
        cx.spawn_in(window, async move |shell, cx| {
            while let Ok(event) = events.recv().await {
                let finished = matches!(
                    event,
                    JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
                );
                let _ = shell.update_in(cx, |shell, window, cx| {
                    shell.handle_job_event(id, event, window, cx)
                });
                if finished {
                    break;
                }
            }
        })
        .detach();
        self.notify_panels(cx);
        cx.notify();
    }

    pub(super) fn cancel_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.active_job {
            job.cancel();
            *self.shared.status.borrow_mut() = "Cancelling job…".to_owned();
            self.notify_panels(cx);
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
        match event {
            JobEvent::Output(output) => self.append_job_output(&output),
            JobEvent::TestReport(report) => {
                self.append_job_output(&format!(
                    "{} · {} · {:?}",
                    report.file.display(),
                    report.name,
                    report.status
                ));
                if let Some(message) = report.message {
                    self.append_job_output(&message);
                }
                if let Some(traceback) = report.traceback {
                    self.append_job_output(&traceback);
                }
                self.append_job_output(&report.output);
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
                        timing,
                        utilization,
                    });
                }
            }
            JobEvent::Finished { message, success } => {
                let is_build = self.active_job_is_build;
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
                *self.shared.status.borrow_mut() = message.clone();
                self.append_job_output(&message);
                if !success {
                    *self.shared.status.borrow_mut() =
                        format!("Job finished with failures: {message}");
                }
                if success && is_build {
                    self.focus_summary_panel(window, cx);
                }
                self.active_job = None;
                self.active_job_is_build = false;
            }
            JobEvent::Failed(error) => {
                if matches!(
                    self.shared.last_build.borrow().as_ref(),
                    Some(BuildState::Running)
                ) {
                    *self.shared.last_build.borrow_mut() = Some(BuildState::Failed(error.clone()));
                }
                *self.shared.status.borrow_mut() = format!("Job failed: {error}");
                self.append_job_output(&error);
                self.active_job = None;
                self.active_job_is_build = false;
            }
            JobEvent::Cancelled => {
                if matches!(
                    self.shared.last_build.borrow().as_ref(),
                    Some(BuildState::Running)
                ) {
                    *self.shared.last_build.borrow_mut() = Some(BuildState::Cancelled);
                }
                *self.shared.status.borrow_mut() = "Job cancelled.".to_owned();
                self.append_job_output("Job cancelled.");
                self.active_job = None;
                self.active_job_is_build = false;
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
        self.notify_panels(cx);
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
