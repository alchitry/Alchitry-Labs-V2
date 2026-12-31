use alchitry_boards::{BOARDS, Board, FpgaFamily};
use alchitry_project::{CORES_DIR, set_project_board};
use gpui_kit::{Context, Window};

use crate::ui::ConfirmationPrompt;
use crate::windows::component_library::installed_catalog_components;

use crate::services::jobs::JobHandle;
use crate::workspace::WorkspaceShell;

fn project_board_incompatibility_reason_for(
    session: Option<&crate::services::project::ProjectSession>,
    board: Board,
) -> Option<String> {
    let Some(session) = session else {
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
    let mut incompatible_constraints = session
        .info
        .files
        .iter()
        .filter_map(|file| {
            let format = file.language.native_constraint_format()?;
            (!format.supports_family(board.family())).then(|| {
                let name = file
                    .path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| file.path.display().to_string());
                (format, name)
            })
        })
        .collect::<Vec<_>>();
    incompatible_constraints.sort_by(|left, right| left.1.cmp(&right.1));
    incompatible_constraints.dedup();
    if !incompatible_constraints.is_empty() {
        let vendor = incompatible_constraints[0]
            .0
            .supported_vendor()
            .unwrap_or("compatible");
        let names = incompatible_constraints
            .iter()
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if incompatible_constraints.len() == 1 {
            let format = incompatible_constraints[0].0.name();
            reasons.push(format!(
                    "Uses {format} constraint file ({names}), which is only supported on {vendor} boards."
                ));
        } else {
            reasons.push(format!(
                    "Uses native constraint files ({names}), which are only supported on {vendor} boards."
                ));
        }
    }
    let mut incompatible_components =
        installed_catalog_components(&session.info, &session.component_library)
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
                format!("Installed components \"{first}\" and \"{second}\" do not support {board}.")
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

fn board_switch_disabled_reason_for(
    session: Option<&crate::services::project::ProjectSession>,
    has_active_job: bool,
    board: Board,
) -> Option<String> {
    let current_board = session.and_then(|session| session.info.board);
    if has_active_job && current_board != Some(board) {
        return Some("Wait for the current job to finish before changing boards.".to_owned());
    }
    project_board_incompatibility_reason_for(session, board)
}

impl WorkspaceShell {
    pub(crate) fn project_board_incompatibility_reason(&self, board: Board) -> Option<String> {
        let session = self.shared.session.borrow();
        project_board_incompatibility_reason_for(session.as_ref(), board)
    }

    pub(in crate::workspace) fn board_switch_disabled_reason(
        &self,
        board: Board,
    ) -> Option<String> {
        let session = self.shared.session.borrow();
        board_switch_disabled_reason_for(session.as_ref(), self.active_job.is_some(), board)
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

        let project_revision = self.project_revision;
        let names = ip_names.join(", ");
        self.open_confirmation_dialog(
            "Regenerate IP cores?",
            ConfirmationPrompt::new(
                format!(
                    "This project has IP cores ({names}). Changing to {board} will regenerate all IP cores with Vivado. Continue?"
                ),
                "Regenerate",
                "Cancel",
            ),
            window,
            cx,
            move |shell, confirmed, window, cx| {
                if shell.project_revision == project_revision && confirmed {
                    shell.apply_board(board, true, window, cx);
                }
            },
        );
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
            let Some(cores_dir) = info.path.parent().map(|parent| parent.join(CORES_DIR)) else {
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
            let initial_status = if xci_files.len() > 1 {
                format!("Regenerating IP cores 1/{}", xci_files.len())
            } else {
                "Regenerating IP cores".to_owned()
            };
            #[cfg(test)]
            let job = if let Some(hook) = self.test_regenerate_ip_hook.clone() {
                hook.borrow_mut()(board, xci_files)
            } else {
                JobHandle::regenerate_ip_cores(
                    info.path.clone(),
                    board,
                    cores_dir,
                    xci_files,
                    config.vivado_path,
                )
            };
            #[cfg(not(test))]
            let job = JobHandle::regenerate_ip_cores(
                info.path.clone(),
                board,
                cores_dir,
                xci_files,
                config.vivado_path,
            );
            self.launch_job(job, &initial_status, window, cx);
        } else {
            *self.shared.status.borrow_mut() = format!("Project board changed to {board}.");
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_boards::Board;
    use alchitry_diagnostics::FileId;
    use alchitry_library::ComponentLibrary;
    use alchitry_project::{
        ConstraintFormat, FileRole, IpCoreInfo, Language, ProjectFileInfo, ProjectInfo, Workspace,
    };

    use super::{board_switch_disabled_reason_for, project_board_incompatibility_reason_for};
    use crate::services::{
        analysis::AnalysisController, document::DocumentStore, project::ProjectSession,
    };

    fn dummy_session(
        board: Option<Board>,
        files: Vec<ProjectFileInfo>,
        ip_cores: Vec<IpCoreInfo>,
        component_library: ComponentLibrary,
    ) -> ProjectSession {
        let info = ProjectInfo {
            path: PathBuf::from("/tmp/demo/demo.alp"),
            version: None,
            name: "demo".to_owned(),
            board,
            top: None,
            top_file: None,
            files,
            ip_cores,
            candidates: Vec::new(),
            bitstream_xdc: None,
            sv_defines: Vec::new(),
            sv_include_dirs: Vec::new(),
        };
        ProjectSession {
            analysis: AnalysisController::new(Workspace::new(), [], Vec::new(), None),
            documents: DocumentStore::default(),
            info,
            component_library,
            diagnostic_count: 0,
            diagnostics_pending: false,
        }
    }

    fn ip_core(name: &str) -> IpCoreInfo {
        IpCoreInfo {
            name: name.to_owned(),
            stub: None,
            xci: None,
            xci_file: None,
            files: Vec::new(),
            vlnv: None,
            part: None,
            sim_sources: Vec::new(),
            generated: true,
        }
    }

    fn constraint_file(id: u32, name: &str, format: ConstraintFormat) -> ProjectFileInfo {
        ProjectFileInfo {
            id: FileId(id),
            path: PathBuf::from(format!("/tmp/demo/constraint/{name}")),
            language: Language::NativeConstraint(format),
            role: FileRole::Source,
        }
    }

    fn user_component_dir(
        names: &[&str],
        supported_board: &str,
    ) -> (PathBuf, ComponentLibrary, Vec<ProjectFileInfo>) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-board-workflow-test-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let mut files = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let file_path = root.join(format!("comp_{index}.luc"));
            let text = format!(
                "/**\n\"name\": \"{name}\", \"description\": \"test\", \"supportedBoards\": [\"{supported_board}\"]\n**/\nmodule comp_{index} () {{}}\n"
            );
            fs::write(&file_path, text).unwrap();
            files.push(ProjectFileInfo {
                id: FileId(50 + index as u32),
                path: file_path,
                language: Language::Lucid,
                role: FileRole::Library,
            });
        }
        let library = ComponentLibrary::new([root.clone()]);
        (root, library, files)
    }

    #[test]
    fn no_project_reports_open_project_reason() {
        assert_eq!(
            project_board_incompatibility_reason_for(None, Board::AuV2T35).as_deref(),
            Some("Open a project before changing boards.")
        );
    }

    #[test]
    fn ip_cores_report_singular_and_plural_on_ice40_only() {
        let one = dummy_session(
            Some(Board::AuV2T35),
            Vec::new(),
            vec![ip_core("clk_wiz")],
            ComponentLibrary::default(),
        );
        assert_eq!(
            project_board_incompatibility_reason_for(Some(&one), Board::Cu).as_deref(),
            Some("Uses Vivado IP core (clk_wiz), which is not supported on iCE40 boards.")
        );
        assert_eq!(
            project_board_incompatibility_reason_for(Some(&one), Board::AuV2T50),
            None
        );

        let two = dummy_session(
            Some(Board::AuV2T35),
            Vec::new(),
            vec![ip_core("mig"), ip_core("clk_wiz"), ip_core("clk_wiz")],
            ComponentLibrary::default(),
        );
        assert_eq!(
            project_board_incompatibility_reason_for(Some(&two), Board::CuV2).as_deref(),
            Some("Uses Vivado IP cores (clk_wiz, mig), which are not supported on iCE40 boards.")
        );
    }

    #[test]
    fn native_constraints_report_singular_and_plural_incompatibility() {
        let one = dummy_session(
            Some(Board::AuV2T35),
            vec![constraint_file(1, "pins.xdc", ConstraintFormat::Xdc)],
            Vec::new(),
            ComponentLibrary::default(),
        );
        let reason = project_board_incompatibility_reason_for(Some(&one), Board::Cu).unwrap();
        assert!(
            reason.contains("Uses XDC constraint file (pins.xdc)"),
            "{reason}"
        );
        assert_eq!(
            project_board_incompatibility_reason_for(Some(&one), Board::AuV2T50),
            None
        );

        let two = dummy_session(
            Some(Board::AuV2T35),
            vec![
                constraint_file(1, "z.xdc", ConstraintFormat::Xdc),
                constraint_file(2, "a.xdc", ConstraintFormat::Xdc),
            ],
            Vec::new(),
            ComponentLibrary::default(),
        );
        let reason = project_board_incompatibility_reason_for(Some(&two), Board::Cu).unwrap();
        assert!(
            reason.contains("Uses native constraint files (a.xdc, z.xdc)"),
            "{reason}"
        );
    }

    #[test]
    fn incompatible_components_format_one_two_and_three_plus_and_concatenate_reasons() {
        let (root1, lib1, files1) = user_component_dir(&["Alpha"], "Au");
        let s1 = dummy_session(Some(Board::Au), files1, Vec::new(), lib1);
        assert_eq!(
            project_board_incompatibility_reason_for(Some(&s1), Board::Cu).as_deref(),
            Some("Installed component \"Alpha\" does not support Alchitry Cu.")
        );
        let _ = fs::remove_dir_all(root1);

        let (root2, lib2, files2) = user_component_dir(&["Beta", "Alpha"], "Au");
        let s2 = dummy_session(Some(Board::Au), files2, Vec::new(), lib2);
        assert_eq!(
            project_board_incompatibility_reason_for(Some(&s2), Board::Cu).as_deref(),
            Some("Installed components \"Alpha\" and \"Beta\" do not support Alchitry Cu.")
        );
        let _ = fs::remove_dir_all(root2);

        let (root3, lib3, mut files3) =
            user_component_dir(&["Delta", "Beta", "Alpha", "Gamma"], "Au");
        files3.push(constraint_file(99, "pins.xdc", ConstraintFormat::Xdc));
        let s3 = dummy_session(Some(Board::Au), files3, vec![ip_core("clk_wiz")], lib3);
        let combined = project_board_incompatibility_reason_for(Some(&s3), Board::Cu).unwrap();
        assert!(
            combined.contains("Uses Vivado IP core (clk_wiz)"),
            "{combined}"
        );
        assert!(
            combined.contains("Uses XDC constraint file (pins.xdc)"),
            "{combined}"
        );
        assert!(
            combined.contains(
                "Installed components \"Alpha\", \"Beta\", and 2 more do not support Alchitry Cu."
            ),
            "{combined}"
        );
        let _ = fs::remove_dir_all(root3);
    }

    #[test]
    fn board_switch_disabled_reason_blocks_other_boards_while_job_running() {
        let session = dummy_session(
            Some(Board::AuV2T35),
            Vec::new(),
            Vec::new(),
            ComponentLibrary::default(),
        );
        assert_eq!(
            board_switch_disabled_reason_for(Some(&session), true, Board::AuV2T50).as_deref(),
            Some("Wait for the current job to finish before changing boards.")
        );
        assert_eq!(
            board_switch_disabled_reason_for(Some(&session), true, Board::AuV2T35),
            None
        );
        assert_eq!(
            board_switch_disabled_reason_for(Some(&session), false, Board::AuV2T50),
            None
        );
    }
}
