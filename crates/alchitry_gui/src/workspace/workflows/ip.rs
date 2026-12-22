use std::path::PathBuf;

use alchitry_boards::FpgaFamily;
use alchitry_project::{CORES_DIR, delete_project_ip_core, sync_project_ip_cores};
use gpui_kit::{Context, Window};

use crate::services::jobs::JobHandle;
use crate::ui::ConfirmationPrompt;
use crate::workspace::WorkspaceShell;

impl WorkspaceShell {
    pub(crate) fn open_vivado_ip_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before opening Vivado.".to_owned();
            cx.notify();
            return;
        }

        let Some((project, board)) = self.shared.session.borrow().as_ref().and_then(|session| {
            session
                .info
                .board
                .map(|board| (session.info.path.clone(), board))
        }) else {
            *self.shared.status.borrow_mut() =
                "Open a project with an Xilinx board before opening Vivado.".to_owned();
            cx.notify();
            return;
        };
        if board.family() != FpgaFamily::Artix7 {
            *self.shared.status.borrow_mut() =
                "Vivado IP Catalog is only available for Xilinx boards.".to_owned();
            cx.notify();
            return;
        }
        let Some(cores_dir) = project.parent().map(|directory| directory.join(CORES_DIR)) else {
            *self.shared.status.borrow_mut() =
                "Could not locate project cores directory.".to_owned();
            cx.notify();
            return;
        };
        let config = self.settings_store.settings().to_build_config();
        self.external_tool_running = true;
        self.refresh_project_after_job = true;
        self.focus_output_panel(window, cx);
        self.launch_job(
            JobHandle::open_ip_catalog(project, board, cores_dir, config.vivado_path),
            "Opening Vivado IP Catalog",
            window,
            cx,
        );
    }

    pub(crate) fn request_mig_core(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before generating a MIG core.".to_owned();
            cx.notify();
            return;
        }

        let Some((project, board, has_mig_core)) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| {
                (
                    session.info.path.clone(),
                    session.info.board,
                    session
                        .info
                        .ip_cores
                        .iter()
                        .any(|core| core.name == "mig_7series_0"),
                )
            })
            .and_then(|(project, board, has_core)| board.map(|board| (project, board, has_core)))
        else {
            *self.shared.status.borrow_mut() =
                "Open a project with a board that supports MIG before generating a core."
                    .to_owned();
            cx.notify();
            return;
        };
        let Some(cores_dir) = project.parent().map(|directory| directory.join(CORES_DIR)) else {
            *self.shared.status.borrow_mut() =
                "Could not locate project cores directory.".to_owned();
            cx.notify();
            return;
        };
        if has_mig_core {
            *self.shared.status.borrow_mut() =
                "The project already contains a MIG core (mig_7series_0). Right-click it in the Project panel to regenerate or delete it."
                    .to_owned();
            cx.notify();
            return;
        }
        if cores_dir.join("mig_7series_0").exists() {
            *self.shared.status.borrow_mut() =
                "A cores/mig_7series_0 folder already exists on disk. Run Sync IP Cores to register or delete it."
                    .to_owned();
            cx.notify();
            return;
        }
        if board.family() != FpgaFamily::Artix7 || alchitry_library::mig_project(board).is_none() {
            *self.shared.status.borrow_mut() =
                format!("A MIG core cannot be generated for {board}.");
            cx.notify();
            return;
        }

        let config = self.settings_store.settings().to_build_config();
        self.refresh_project_after_job = true;
        self.focus_output_panel(window, cx);
        self.launch_job(
            JobHandle::generate_mig_core(project, board, cores_dir, config.vivado_path),
            "Generating MIG Core (DDR)",
            window,
            cx,
        );
    }

    pub(crate) fn regenerate_all_ip_cores(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before regenerating IP cores.".to_owned();
            cx.notify();
            return;
        }

        let Some((project, board, xci_files)) =
            self.shared.session.borrow().as_ref().and_then(|session| {
                let board = session.info.board?;
                let mut xci_files = session
                    .info
                    .ip_cores
                    .iter()
                    .filter_map(|core| core.xci.clone())
                    .filter(|path| path.is_file())
                    .collect::<Vec<_>>();
                xci_files.sort();
                xci_files.dedup();
                Some((session.info.path.clone(), board, xci_files))
            })
        else {
            *self.shared.status.borrow_mut() =
                "Open a project with an Xilinx board before regenerating IP cores.".to_owned();
            cx.notify();
            return;
        };
        if board.family() != FpgaFamily::Artix7 {
            *self.shared.status.borrow_mut() =
                "IP cores can only be regenerated for Xilinx boards.".to_owned();
            cx.notify();
            return;
        }
        if xci_files.is_empty() {
            *self.shared.status.borrow_mut() =
                "No IP cores with XCI files are available to regenerate.".to_owned();
            cx.notify();
            return;
        }
        let Some(cores_dir) = project.parent().map(|directory| directory.join(CORES_DIR)) else {
            *self.shared.status.borrow_mut() =
                "Could not locate project cores directory.".to_owned();
            cx.notify();
            return;
        };

        let config = self.settings_store.settings().to_build_config();
        self.refresh_project_after_job = true;
        self.focus_output_panel(window, cx);
        #[cfg(test)]
        let job = if let Some(hook) = self.test_regenerate_ip_hook.clone() {
            hook.borrow_mut()(board, xci_files)
        } else {
            JobHandle::regenerate_ip_cores(
                project,
                board,
                cores_dir,
                xci_files,
                config.vivado_path,
            )
        };
        #[cfg(not(test))]
        let job = JobHandle::regenerate_ip_cores(
            project,
            board,
            cores_dir,
            xci_files,
            config.vivado_path,
        );
        self.launch_job(job, "Regenerating IP cores", window, cx);
    }

    pub(crate) fn request_regenerate_ip_core(
        &mut self,
        core_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((board, xci_file)) = self.shared.session.borrow().as_ref().and_then(|session| {
            let board = session.info.board?;
            let xci = session
                .info
                .ip_cores
                .iter()
                .find(|core| core.name == core_name)
                .and_then(|core| core.xci.clone());
            Some((board, xci))
        }) else {
            *self.shared.status.borrow_mut() =
                "Open a project with an Xilinx board before regenerating IP cores.".to_owned();
            cx.notify();
            return;
        };
        if let Some(job) = &self.active_job {
            if job.is_regenerating_ip_core(core_name, xci_file.as_deref()) {
                return;
            }
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before regenerating IP cores.".to_owned();
            cx.notify();
            return;
        }
        if board.family() != FpgaFamily::Artix7 {
            *self.shared.status.borrow_mut() =
                "IP cores can only be regenerated for Xilinx boards.".to_owned();
            cx.notify();
            return;
        }
        if !xci_file.as_ref().is_some_and(|path| path.is_file()) {
            *self.shared.status.borrow_mut() = format!(
                "Cannot regenerate `{core_name}` because its XCI file is missing. Delete the IP core and recreate it."
            );
            cx.notify();
            return;
        }

        let project_revision = self.project_revision;
        let core_name = core_name.to_owned();
        let prompt = ConfirmationPrompt::new(
            format!(
                "IP core \"{core_name}\" targets a different FPGA part than {board}. Regenerate it for {board} with Vivado?"
            ),
            "Regenerate",
            "Cancel",
        );
        self.open_confirmation_dialog(
            "Regenerate IP Core",
            prompt,
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if shell.project_revision == project_revision && confirmed {
                    shell.regenerate_ip_core(&core_name, window, cx);
                }
            },
        );
    }

    pub(crate) fn regenerate_ip_core(
        &mut self,
        core_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before regenerating IP cores.".to_owned();
            cx.notify();
            return;
        }

        let Some((project, board, xci_file)) =
            self.shared.session.borrow().as_ref().and_then(|session| {
                let board = session.info.board?;
                let xci = session
                    .info
                    .ip_cores
                    .iter()
                    .find(|core| core.name == core_name)
                    .and_then(|core| core.xci.clone())
                    .filter(|path| path.is_file());
                Some((session.info.path.clone(), board, xci))
            })
        else {
            *self.shared.status.borrow_mut() =
                "Open a project with an Xilinx board before regenerating IP cores.".to_owned();
            cx.notify();
            return;
        };
        if board.family() != FpgaFamily::Artix7 {
            *self.shared.status.borrow_mut() =
                "IP cores can only be regenerated for Xilinx boards.".to_owned();
            cx.notify();
            return;
        }
        let Some(xci_file) = xci_file else {
            *self.shared.status.borrow_mut() = format!(
                "Cannot regenerate `{core_name}` because its XCI file is missing. Delete the IP core and recreate it."
            );
            cx.notify();
            return;
        };
        let Some(cores_dir) = project.parent().map(|directory| directory.join(CORES_DIR)) else {
            *self.shared.status.borrow_mut() =
                "Could not locate project cores directory.".to_owned();
            cx.notify();
            return;
        };

        let config = self.settings_store.settings().to_build_config();
        self.refresh_project_after_job = true;
        self.focus_output_panel(window, cx);
        let xci_files = vec![xci_file];
        #[cfg(test)]
        let job = if let Some(hook) = self.test_regenerate_ip_hook.clone() {
            hook.borrow_mut()(board, xci_files)
        } else {
            JobHandle::regenerate_ip_cores(
                project,
                board,
                cores_dir,
                xci_files,
                config.vivado_path,
            )
        };
        #[cfg(not(test))]
        let job = JobHandle::regenerate_ip_cores(
            project,
            board,
            cores_dir,
            xci_files,
            config.vivado_path,
        );
        self.launch_job(
            job,
            &format!("Regenerating IP core {core_name}"),
            window,
            cx,
        );
    }

    pub(crate) fn sync_ip_cores(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before syncing IP cores.".to_owned();
            cx.notify();
            return;
        }
        let Some(project) = self
            .shared
            .session
            .borrow()
            .as_ref()
            .map(|session| session.info.path.clone())
        else {
            *self.shared.status.borrow_mut() = "Open a project before syncing IP cores.".to_owned();
            cx.notify();
            return;
        };

        match sync_project_ip_cores(&project) {
            Ok(scan) => {
                self.refresh_project_preserving_overlays(window, cx, None);
                *self.shared.status.borrow_mut() = if scan.found.is_empty() {
                    "Synced IP cores: no IP cores found.".to_owned()
                } else if scan.missing_stub.is_empty() {
                    format!("Synced IP cores: {} found.", scan.found.len())
                } else {
                    format!(
                        "Synced IP cores: {} found ({} missing synthesis stub).",
                        scan.found.len(),
                        scan.missing_stub.len()
                    )
                };
            }
            Err(error) => {
                *self.shared.status.borrow_mut() = format!("Could not sync IP cores: {error}");
            }
        }
        cx.notify();
    }

    pub(crate) fn request_delete_ip_core(
        &mut self,
        core_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before deleting an IP core.".to_owned();
            cx.notify();
            return;
        }
        let Some((project_path, stub_path)) =
            self.shared.session.borrow().as_ref().map(|session| {
                let stub_path = session
                    .info
                    .ip_cores
                    .iter()
                    .find(|core| core.name == core_name)
                    .and_then(|core| core.stub)
                    .and_then(|stub_id| {
                        self.shared
                            .documents
                            .borrow()
                            .get(stub_id)
                            .map(|doc| doc.path.clone())
                    });
                (session.info.path.clone(), stub_path)
            })
        else {
            return;
        };
        let deletes_from_disk = project_path
            .parent()
            .is_some_and(|root| root.join(CORES_DIR).join(&core_name).is_dir());
        let (title, message, confirm_label) = if deletes_from_disk {
            (
                "Delete IP core",
                format!("Delete IP core `{core_name}` from the project and disk?"),
                "Delete",
            )
        } else {
            (
                "Remove IP core",
                format!("Remove IP core `{core_name}` from the project?"),
                "Remove",
            )
        };
        let project_revision = self.project_revision;
        self.open_confirmation_dialog(
            title,
            ConfirmationPrompt::new(message, confirm_label, "Cancel").destructive(),
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if shell.project_revision == project_revision && confirmed {
                    shell.delete_ip_core_now(project_path, core_name, stub_path, window, cx);
                }
            },
        );
    }

    pub(crate) fn delete_ip_core_now(
        &mut self,
        project_path: PathBuf,
        core_name: String,
        stub_path: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match delete_project_ip_core(&project_path, &core_name) {
            Ok(()) => {
                *self.shared.status.borrow_mut() = format!("Removed IP core {core_name}.");
                self.refresh_project_with_changes(window, cx, None, None, stub_path);
            }
            Err(error) => {
                *self.shared.status.borrow_mut() =
                    format!("Could not remove IP core {core_name}: {error}");
            }
        }
        cx.notify();
    }
}
