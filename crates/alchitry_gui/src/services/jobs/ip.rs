use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

use alchitry_boards::Board;
use alchitry_build::{
    BuildError, generate_mig_core, initialize_template_ip_cores, open_ip_catalog,
    regenerate_ip_cores,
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
    let result = regenerate_ip_cores(
        board,
        cores_dir,
        xci_files,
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
