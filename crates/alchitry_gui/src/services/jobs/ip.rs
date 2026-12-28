use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use alchitry_boards::Board;
use alchitry_build::{
    BuildError, generate_mig_core, initialize_template_ip_cores, open_ip_catalog,
    regenerate_ip_cores_with_progress,
};
use alchitry_project::sync_project_ip_cores;

use super::{JobEvent, finish_job};

pub(super) fn run_ip_regeneration(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    xci_files: &[PathBuf],
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = regenerate_ip_cores_with_progress(
        board,
        cores_dir,
        xci_files,
        vivado_path,
        cancelled,
        |current, total| {
            if total > 1 {
                let _ = events.send_blocking(JobEvent::Status(format!(
                    "Regenerating IP cores {current}/{total}"
                )));
            }
        },
        |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        },
    );
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        &format!("IP cores regenerated for {board}."),
        "Vivado IP regeneration",
        true,
    );
    finish_job(result, cancelled, events);
}

pub(super) fn run_vivado_ip_catalog(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = open_ip_catalog(board, cores_dir, vivado_path, cancelled, |line| {
        let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
    });
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        "Vivado IP Catalog closed; project IP cores updated.",
        "Vivado IP Catalog",
        true,
    );
    finish_job(result, cancelled, events);
}

pub(super) fn run_mig_generation(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = generate_mig_core(board, cores_dir, vivado_path, cancelled, |line| {
        let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
    });
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        &format!("MIG core generated for {board}."),
        "Vivado MIG core generation",
        false,
    );
    finish_job(result, cancelled, events);
}

pub(super) fn run_template_ip_initialization(
    project: &Path,
    board: Board,
    cores_dir: &Path,
    requires_mig: bool,
    vivado_path: Option<&Path>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = initialize_template_ip_cores(
        board,
        cores_dir,
        requires_mig,
        vivado_path,
        cancelled,
        |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        },
    );
    let result = complete_vivado_ip_job(
        result,
        project,
        events,
        &format!("Template IP cores generated for {board}."),
        "Vivado initial IP generation",
        true,
    );
    finish_job(result, cancelled, events);
}

fn complete_vivado_ip_job(
    result: Result<std::process::ExitStatus, BuildError>,
    project: &Path,
    events: &async_channel::Sender<JobEvent>,
    success_message: &str,
    launched_tool_name: &str,
    sync_on_tool_failure: bool,
) -> Result<String, String> {
    match result {
        Ok(_) => {
            report_ip_core_scan(project, events)?;
            Ok(success_message.to_owned())
        }
        Err(error) => {
            let process_exited = sync_on_tool_failure
                && matches!(
                    &error,
                    BuildError::ToolFailed { tool, .. } if tool == launched_tool_name
                );
            if process_exited {
                report_ip_core_scan(project, events).map_err(|scan_error| {
                    format!("{error}; additionally failed to sync IP cores: {scan_error}")
                })?;
            }
            Err(error.to_string())
        }
    }
}

fn report_ip_core_scan(
    project: &Path,
    events: &async_channel::Sender<JobEvent>,
) -> Result<(), String> {
    let scan = sync_project_ip_cores(project).map_err(|error| error.to_string())?;
    if scan.found.is_empty() && scan.missing_xci.is_empty() {
        let _ = events.send_blocking(JobEvent::Output("No IP cores found.".to_owned()));
    }
    for core in scan.found {
        let _ = events.send_blocking(JobEvent::Output(format!("Found IP core {core}.")));
    }
    for core in scan.missing_stub {
        let _ = events.send_blocking(JobEvent::Output(format!(
            "IP core {core} is missing its synthesis stub; keep Vivado open until synthesis finishes."
        )));
    }
    for core in scan.missing_xci {
        let _ = events.send_blocking(JobEvent::Output(format!(
            "IP core folder {core} does not contain an XCI file and was not registered."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        process::ExitStatus,
        sync::atomic::{AtomicU64, Ordering},
    };

    use alchitry_build::BuildError;

    use super::{JobEvent, complete_vivado_ip_job, report_ip_core_scan};

    fn make_status(code: i32) -> ExitStatus {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw(code << 8)
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(code as u32)
        }
    }

    fn temp_project_alp(tag: &str) -> (PathBuf, PathBuf) {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "alchitry-ip-job-test-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let alp = root.join("demo.alp");
        fs::write(
            &alp,
            r#"{"project":{"type":"V1.4","projectName":"demo","board":"Alchitry Au V2","sourceFiles":[],"constraintFiles":[],"ipCores":[]}}"#,
        )
        .unwrap();
        (root, alp)
    }

    fn drain_output(rx: &async_channel::Receiver<JobEvent>) -> Vec<String> {
        let mut lines = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let JobEvent::Output(line) = event {
                lines.push(line);
            }
        }
        lines
    }

    #[test]
    fn report_ip_core_scan_reports_empty_and_discovered_and_incomplete_cores() {
        let (root, alp) = temp_project_alp("scan");
        let (tx, rx) = async_channel::unbounded();

        report_ip_core_scan(&alp, &tx).unwrap();
        assert_eq!(drain_output(&rx), vec!["No IP cores found."]);

        let good = root.join("cores/clk_wiz");
        fs::create_dir_all(&good).unwrap();
        fs::write(good.join("clk_wiz.xci"), "<xci/>").unwrap();
        let no_xci = root.join("cores/orphan");
        fs::create_dir_all(&no_xci).unwrap();

        report_ip_core_scan(&alp, &tx).unwrap();
        let lines = drain_output(&rx);
        assert!(
            lines.iter().any(|l| l == "Found IP core clk_wiz."),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("clk_wiz is missing its synthesis stub")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("orphan does not contain an XCI file")),
            "{lines:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn complete_vivado_ip_job_handles_ok_and_tool_failed_sync_gating() {
        let (root, alp) = temp_project_alp("complete");
        let (tx, rx) = async_channel::unbounded();

        let msg = complete_vivado_ip_job(
            Ok(make_status(0)),
            &alp,
            &tx,
            "All good.",
            "Vivado IP Catalog",
            true,
        )
        .unwrap();
        assert_eq!(msg, "All good.");
        assert_eq!(drain_output(&rx), vec!["No IP cores found."]);

        // Matching tool with sync_on_tool_failure = true scans before returning Err.
        let err = complete_vivado_ip_job(
            Err(BuildError::ToolFailed {
                tool: "Vivado IP Catalog".to_owned(),
                status: make_status(1),
            }),
            &alp,
            &tx,
            "All good.",
            "Vivado IP Catalog",
            true,
        )
        .unwrap_err();
        assert!(err.contains("Vivado IP Catalog"), "{err}");
        assert_eq!(drain_output(&rx), vec!["No IP cores found."]);

        // sync_on_tool_failure = false skips scan.
        assert!(
            complete_vivado_ip_job(
                Err(BuildError::ToolFailed {
                    tool: "Vivado IP Catalog".to_owned(),
                    status: make_status(1),
                }),
                &alp,
                &tx,
                "All good.",
                "Vivado IP Catalog",
                false,
            )
            .is_err()
        );
        assert!(drain_output(&rx).is_empty());

        // Mismatched tool name skips scan even when sync_on_tool_failure = true.
        assert!(
            complete_vivado_ip_job(
                Err(BuildError::ToolFailed {
                    tool: "Other Tool".to_owned(),
                    status: make_status(1),
                }),
                &alp,
                &tx,
                "All good.",
                "Vivado IP Catalog",
                true,
            )
            .is_err()
        );
        assert!(drain_output(&rx).is_empty());

        // When sync_on_tool_failure triggers a scan failure, both errors are combined.
        let missing_alp = root.join("missing.alp");
        let combined = complete_vivado_ip_job(
            Err(BuildError::ToolFailed {
                tool: "Vivado IP Catalog".to_owned(),
                status: make_status(1),
            }),
            &missing_alp,
            &tx,
            "All good.",
            "Vivado IP Catalog",
            true,
        )
        .unwrap_err();
        assert!(
            combined.contains("additionally failed to sync IP cores"),
            "{combined}"
        );

        let _ = fs::remove_dir_all(root);
    }
}
