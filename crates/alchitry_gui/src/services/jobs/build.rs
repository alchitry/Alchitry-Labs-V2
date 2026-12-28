use std::{path::Path, sync::atomic::AtomicBool};

use alchitry_build::{BuildConfig, TimingStatus, TimingSummary, build};
use alchitry_library::ComponentLibrary;

use crate::services::project::load_saved_workspace_with_library;

use super::{JobEvent, finish_job};

pub(crate) const BUILD_COMPLETED_SUCCESSFULLY: &str = "Build Completed Successfully";
pub(crate) const BUILD_COMPLETED_MARGINAL_TIMING: &str = "Build Completed (marginal timing)";
pub(crate) const BUILD_COMPLETED_TIMING_FAILED: &str = "Build Completed but failed to meet timing";
pub(crate) const BUILD_FAILED: &str = "Build Failed";

pub(crate) fn build_completed_status(timing: Option<&TimingSummary>) -> &'static str {
    match timing.map(|timing| timing.status) {
        Some(TimingStatus::Failed) => BUILD_COMPLETED_TIMING_FAILED,
        Some(TimingStatus::MetWithWarning) => BUILD_COMPLETED_MARGINAL_TIMING,
        _ if timing.is_some_and(TimingSummary::is_failed) => BUILD_COMPLETED_TIMING_FAILED,
        _ => BUILD_COMPLETED_SUCCESSFULLY,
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
            timing: result.timing.clone().map(Box::new),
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
            if let Some(warning) = &timing.marginal_warning {
                summary.push_str(&format!("\nWARNING: {warning}"));
            }
            if let Some(wns) = timing.wns_ns {
                summary.push_str(&format!("\nWorst negative slack: {wns:.3} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                summary.push_str(&format!("\nTotal negative slack: {tns:.3} ns"));
            }
            if let Some(whs) = timing.whs_ns() {
                summary.push_str(&format!("\nWorst hold slack: {whs:.3} ns"));
            }
            if !timing.has_multiple_clocks()
                && let Some(fmax) = timing.estimated_fmax_mhz()
            {
                summary.push_str(&format!("\nEstimated Fmax: {fmax:.1} MHz"));
            }
            if let Some(dcp) = &timing.checkpoint_path {
                summary.push_str(&format!("\nVivado checkpoint: {}", dcp.display()));
            }
        }
        let _ = events.send_blocking(JobEvent::Output(summary));
        Ok::<_, String>(status.to_owned())
    })();
    finish_job(result, cancelled, events);
}
