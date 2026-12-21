use std::{path::Path, sync::atomic::AtomicBool};

use alchitry_build::{BuildConfig, build};
use alchitry_library::ComponentLibrary;

use crate::services::project::load_saved_workspace_with_library;

use super::{JobEvent, finish_job};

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
        let _ = events.send_blocking(JobEvent::BuildReport {
            timing: result.timing.clone(),
            utilization: result.utilization.clone(),
        });
        let mut message = format!("Build completed: {}", result.prepared.directory.display());
        if let Some(bitstream) = result.bitstream {
            message.push_str(&format!("\nBitstream: {}", bitstream.display()));
        }
        if let Some(timing) = result.timing {
            message.push_str(&format!(
                "\nTiming constraints met: {}",
                timing.constraints_met
            ));
            if let Some(wns) = timing.wns_ns {
                message.push_str(&format!("\nWorst negative slack: {wns} ns"));
            }
            if let Some(tns) = timing.tns_ns {
                message.push_str(&format!("\nTotal negative slack: {tns} ns"));
            }
        }
        Ok::<_, String>(message)
    })();
    finish_job(result, cancelled, events);
}
