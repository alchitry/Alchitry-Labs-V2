use alchitry_boards::FpgaFamily;
use gpui_kit::{Context, Window};

use super::shell::WorkspaceShell;
use crate::jobs::JobHandle;

impl WorkspaceShell {
    pub(super) fn open_vivado_ip_catalog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let Some(cores_dir) = project.parent().map(|directory| directory.join("cores")) else {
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

    pub(super) fn request_mig_core(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
        let Some(cores_dir) = project.parent().map(|directory| directory.join("cores")) else {
            *self.shared.status.borrow_mut() =
                "Could not locate project cores directory.".to_owned();
            cx.notify();
            return;
        };
        if has_mig_core || cores_dir.join("mig_7series_0").exists() {
            *self.shared.status.borrow_mut() =
                "The project already contains a MIG core (mig_7series_0).".to_owned();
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
}
