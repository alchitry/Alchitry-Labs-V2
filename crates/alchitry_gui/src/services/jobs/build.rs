use std::{path::Path, sync::atomic::AtomicBool};

use alchitry_build::{BuildConfig, TimingSummary, build};
use alchitry_library::ComponentLibrary;

use crate::services::project::load_saved_workspace_with_library;

use super::{JobEvent, finish_job};

pub(crate) const BUILD_COMPLETED_SUCCESSFULLY: &str = "Build Completed Successfully";
pub(crate) const BUILD_COMPLETED_TIMING_FAILED: &str =
    "Build Completed but failed to meet timing";
pub(crate) const BUILD_FAILED: &str = "Build Failed";

pub(crate) fn build_completed_status(timing: Option<&TimingSummary>) -> &'static str {
    if timing.is_some_and(|timing| !timing.constraints_met) {
        BUILD_COMPLETED_TIMING_FAILED
    } else {
        BUILD_COMPLETED_SUCCESSFULLY
    }
}

pub(super) fn run_build(
    project: &Path,
    config: &BuildConfig,
    component_library: &ComponentLibrary,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = (|| {
        let (mut workspace, info) = load_saved_workspace_with_library(project, component_library)?;
        let directory = info
            .path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("build");
        let result = build(&mut workspace, &directory, config, cancelled, |line| {
            let _ = events.send_blocking(JobEvent::Output(line.to_owned()));
        })
        .map_err(|error| error.to_string())?;
        let status = build_completed_status(result.timing.as_ref());
        let _ = events.send_blocking(JobEvent::BuildReport {
            timing: result.timing.clone(),
            utilization: result.utilization.clone(),
        });
        let mut summary = format!("Build completed: {}", result.prepared.directory.display());
        if let Some(bitstream) = result.bitstream {
            summary.push_str(&format!("\nBitstream: {}", bitstream.display()));
        }
        if let Some(timing) = result.timing {
            summary.push_str(&format!(
                "\nTiming constraints met: {}",
                timing.constraints_met
            ));
            if let Some(wns) = timing.wns_ns {
                summary.push_str(&format!("\nWorst negative slack: {wns} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                summary.push_str(&format!("\nTotal negative slack: {tns} ns"));
            }
        }
        let _ = events.send_blocking(JobEvent::Output(summary));
        Ok::<_, String>(status.to_owned())
    })();
    finish_job(result, cancelled, events);
}
