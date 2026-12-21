use alchitry_boards::{BOARDS, Board, FpgaFamily};
use alchitry_project::set_project_board;
use gpui_kit::{Context, Window};
use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};

use crate::windows::component_library::installed_catalog_components;

use crate::services::jobs::JobHandle;
use crate::workspace::WorkspaceShell;

impl WorkspaceShell {
    pub(in crate::workspace) fn project_board_incompatibility_reason(
        &self,
        board: Board,
    ) -> Option<String> {
        let session = self.shared.session.borrow();
        let Some(session) = session.as_ref() else {
            return Some("Open a project before changing boards.".to_owned());
        };
        let mut reasons = Vec::new();
        if !session.info.ip_cores.is_empty() && board.family() == FpgaFamily::Ice40 {
            let mut names = session
                .info
                .ip_cores
                .iter()
                .map(|core| core.name.as_str())
                .collect::<Vec<_>>();
            names.sort_unstable();
            names.dedup();
            let list = names.join(", ");
            if names.len() == 1 {
                reasons.push(format!(
                    "Uses Vivado IP core ({list}), which is not supported on iCE40 boards."
                ));
            } else {
                reasons.push(format!(
                    "Uses Vivado IP cores ({list}), which are not supported on iCE40 boards."
                ));
            }
        }
        let mut incompatible_components = installed_catalog_components(&session.info)
            .into_iter()
            .filter(|component| !component.component.supports_board(board))
            .map(|component| component.component.name.clone())
            .collect::<Vec<_>>();
        incompatible_components.sort();
        incompatible_components.dedup();
        if !incompatible_components.is_empty() {
            let summary = match incompatible_components.as_slice() {
                [only] => format!("Installed component \"{only}\" does not support {board}."),
                [first, second] => {
                    format!(
                        "Installed components \"{first}\" and \"{second}\" do not support {board}."
                    )
                }
                [first, second, rest @ ..] => format!(
                    "Installed components \"{first}\", \"{second}\", and {} more do not support {board}.",
                    rest.len()
                ),
                [] => unreachable!(),
            };
            reasons.push(summary);
        }
        (!reasons.is_empty()).then(|| reasons.join(" "))
    }

    pub(in crate::workspace) fn board_switch_disabled_reason(
        &self,
        board: Board,
    ) -> Option<String> {
        let current_board = self
            .shared
            .session
            .borrow()
            .as_ref()
            .and_then(|session| session.info.board);
        if self.active_job.is_some() && current_board != Some(board) {
            return Some("Wait for the current job to finish before changing boards.".to_owned());
        }
        self.project_board_incompatibility_reason(board)
    }

    pub(in crate::workspace) fn compatible_boards(&self) -> Vec<Board> {
        if self.shared.session.borrow().is_none() {
            return Vec::new();
        }
        BOARDS
            .into_iter()
            .filter(|board| self.project_board_incompatibility_reason(*board).is_none())
            .collect()
    }

    pub(in crate::workspace) fn request_board_change(
        &mut self,
        board: Board,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            *self.shared.status.borrow_mut() =
                "Wait for the current job to finish before changing boards.".to_owned();
            cx.notify();
            return;
        }

        let (current_board, ip_names) = {
            let session = self.shared.session.borrow();
            let Some(session) = session.as_ref() else {
                return;
            };
            (
                session.info.board,
                session
                    .info
                    .ip_cores
                    .iter()
                    .map(|core| core.name.clone())
                    .collect::<Vec<_>>(),
            )
        };
        if current_board == Some(board) {
            return;
        }
        if !self.compatible_boards().contains(&board) {
            *self.shared.status.borrow_mut() =
                format!("{board} is not compatible with this project.");
            cx.notify();
            return;
        }

        if ip_names.is_empty() {
            self.apply_board(board, false, window, cx);
            return;
        }

        let Some((dialog_id, project_revision)) = self.begin_dialog() else {
            return;
        };
        let names = ip_names.join(", ");
        cx.spawn_in(window, async move |this, cx| {
            let result = AsyncMessageDialog::new()
                .set_level(MessageLevel::Warning)
                .set_title("Regenerate IP cores?")
                .set_description(format!(
                    "This project has IP cores ({names}). Changing to {board} will regenerate all IP cores with Vivado. Continue?"
                ))
                .set_buttons(MessageButtons::OkCancel)
                .show()
                .await;
            let _ = this.update_in(cx, |shell, window, cx| {
                if !shell.dialog_is_current(dialog_id, project_revision) {
                    return;
                }
                shell.finish_dialog(dialog_id);
                if result == MessageDialogResult::Ok {
                    shell.apply_board(board, true, window, cx);
                }
            });
        })
        .detach();
    }

    fn apply_board(
        &mut self,
        board: Board,
        regenerate_ip: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((info, xci_files, missing_xci)) =
            self.shared.session.borrow().as_ref().map(|session| {
                let mut xci_files = session
                    .info
                    .ip_cores
                    .iter()
                    .filter_map(|core| core.xci.clone())
                    .collect::<Vec<_>>();
                xci_files.sort();
                xci_files.dedup();
                let missing_xci = session.info.ip_cores.iter().any(|core| core.xci.is_none());
                (session.info.clone(), xci_files, missing_xci)
            })
        else {
            return;
        };
        if regenerate_ip && missing_xci {
            *self.shared.status.borrow_mut() =
                "Cannot change boards because one or more IP cores are missing their XCI file."
                    .to_owned();
            cx.notify();
            return;
        }
        if let Err(error) = set_project_board(&info.path, board) {
            *self.shared.status.borrow_mut() = format!("Could not change project board: {error}");
            cx.notify();
            return;
        }

        self.refresh_project_preserving_overlays(window, cx, None);
        if regenerate_ip {
            let Some(cores_dir) = info.path.parent().map(|parent| parent.join("cores")) else {
                *self.shared.status.borrow_mut() =
                    "Could not locate project IP directory.".to_owned();
                cx.notify();
                return;
            };
            if xci_files.is_empty() {
                *self.shared.status.borrow_mut() =
                    "The project has IP cores but no XCI files to regenerate.".to_owned();
                cx.notify();
                return;
            }
            let config = self.settings_store.settings().to_build_config();
            self.refresh_project_after_job = true;
            self.focus_output_panel(window, cx);
            self.launch_job(
                JobHandle::regenerate_ip_cores(
                    info.path.clone(),
                    board,
                    cores_dir,
                    xci_files,
                    config.vivado_path,
                ),
                "Regenerating IP cores",
                window,
                cx,
            );
        } else {
            *self.shared.status.borrow_mut() = format!("Project board changed to {board}.");
            cx.notify();
        }
    }
}
