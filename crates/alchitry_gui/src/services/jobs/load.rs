use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use alchitry_boards::FpgaFamily;
use alchitry_build::board_bin_path;
use alchitry_interface::{
    LoadStage, LogListener, ProgressBarHandle, UsbUtil, erase, load_file, set_log_listener,
};

use crate::services::project::load_saved_workspace;

use super::{JobEvent, LoadEvent, LoadFailureKind, LoadTarget, finish_job};

struct LoadFailure {
    kind: LoadFailureKind,
    title: String,
    summary: String,
    detail: Option<String>,
}

pub(super) fn run_load(
    project: &Path,
    target: LoadTarget,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result: Result<String, LoadFailure> = (|| {
        if cancelled.load(Ordering::Acquire) {
            return Err(LoadFailure {
                kind: LoadFailureKind::Other,
                title: "Load cancelled".to_owned(),
                summary: "Load was cancelled.".to_owned(),
                detail: None,
            });
        }
        let (_, info) = load_saved_workspace(project).map_err(|error| LoadFailure {
            kind: LoadFailureKind::Other,
            title: "Could not read project".to_owned(),
            summary: error,
            detail: None,
        })?;
        let board = info.board.ok_or_else(|| LoadFailure {
            kind: LoadFailureKind::NoBoardSelected,
            title: "No board selected".to_owned(),
            summary: "A board must be selected before loading.".to_owned(),
            detail: None,
        })?;

        let (bin_path, file_name, total_bytes) = if target == LoadTarget::Erase {
            (None, None, None)
        } else {
            let build_dir = info
                .path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("build");
            let bin_path = board_bin_path(build_dir, board);
            let file_name = bin_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            let total_bytes = std::fs::metadata(&bin_path).ok().map(|meta| meta.len());
            (Some(bin_path), file_name, total_bytes)
        };

        let _ = events.send_blocking(JobEvent::Load(LoadEvent::Started {
            board: Some(board),
            target,
            file_name: file_name.clone(),
            total_bytes,
        }));

        if target == LoadTarget::Ram && board.family() == FpgaFamily::Ice40 {
            return Err(LoadFailure {
                kind: LoadFailureKind::UnsupportedRam,
                title: "RAM load unsupported".to_owned(),
                summary: format!(
                    "Loading {board} to RAM is not supported; load it to flash instead."
                ),
                detail: None,
            });
        }

        if let Some(bin_path) = &bin_path
            && !bin_path.is_file()
        {
            return Err(LoadFailure {
                kind: LoadFailureKind::MissingBitstream,
                title: "No bitstream built".to_owned(),
                summary: format!(
                    "Bitstream not found at {}. Build the project first.",
                    bin_path.display()
                ),
                detail: None,
            });
        }

        let _ = events.send_blocking(JobEvent::Load(LoadEvent::Stage(LoadStage::DetectingBoard)));
        let attached_boards =
            UsbUtil::try_detect_attached_boards().map_err(|error| LoadFailure {
                kind: LoadFailureKind::Hardware,
                title: "USB detection failed".to_owned(),
                summary: format!("Could not detect attached boards: {error}"),
                detail: Some(error.to_string()),
            })?;
        if !attached_boards
            .get(&Some(board))
            .is_some_and(|count| *count > 0)
        {
            return Err(LoadFailure {
                kind: LoadFailureKind::NoBoard,
                title: "Board not detected".to_owned(),
                summary: format!("No {board} found."),
                detail: Some(format!(
                    "Connect an {board} via USB and ensure no other tool holds the FTDI interface."
                )),
            });
        }
        if cancelled.load(Ordering::Acquire) {
            return Err(LoadFailure {
                kind: LoadFailureKind::Other,
                title: "Load cancelled".to_owned(),
                summary: "Load was cancelled.".to_owned(),
                detail: None,
            });
        }

        set_log_listener(Some(Arc::new(LoadJobListener {
            events: events.clone(),
        })));
        let listener_guard = JobLogListenerGuard;
        let loaded = match target {
            LoadTarget::Ram => load_file(
                board,
                0,
                bin_path.as_deref().ok_or_else(|| LoadFailure {
                    kind: LoadFailureKind::MissingBitstream,
                    title: "Missing bitstream".to_owned(),
                    summary: "Missing bitstream path.".to_owned(),
                    detail: None,
                })?,
                false,
            ),
            LoadTarget::Flash => load_file(
                board,
                0,
                bin_path.as_deref().ok_or_else(|| LoadFailure {
                    kind: LoadFailureKind::MissingBitstream,
                    title: "Missing bitstream".to_owned(),
                    summary: "Missing bitstream path.".to_owned(),
                    detail: None,
                })?,
                true,
            ),
            LoadTarget::Erase => erase(board, 0),
        }
        .map_err(|error| {
            let message = error.to_string();
            LoadFailure {
                kind: LoadFailureKind::Hardware,
                title: match target {
                    LoadTarget::Ram => "RAM load failed",
                    LoadTarget::Flash => "Flash programming failed",
                    LoadTarget::Erase => "Flash erase failed",
                }
                .to_owned(),
                summary: message.clone(),
                detail: Some(message),
            }
        })?;
        drop(listener_guard);
        if !loaded {
            return Err(LoadFailure {
                kind: LoadFailureKind::NoBoard,
                title: "Board not detected".to_owned(),
                summary: format!("No {board} found."),
                detail: None,
            });
        }
        Ok(match target {
            LoadTarget::Ram => format!("Loaded {board} to RAM."),
            LoadTarget::Flash => format!("Loaded {board} to flash."),
            LoadTarget::Erase => format!("Erased flash on {board}."),
        })
    })();

    match result {
        Ok(message) => {
            let _ = events.send_blocking(JobEvent::Load(LoadEvent::Succeeded {
                message: message.clone(),
            }));
            finish_job(Ok(message), cancelled, events);
        }
        Err(_) if cancelled.load(Ordering::Acquire) => {
            let _ = events.send_blocking(JobEvent::Load(LoadEvent::Cancelled));
            finish_job(Err("Load was cancelled.".to_owned()), cancelled, events);
        }
        Err(failure) => {
            let summary = failure.summary.clone();
            let _ = events.send_blocking(JobEvent::Load(LoadEvent::Failed {
                kind: failure.kind,
                title: failure.title,
                summary: failure.summary,
                detail: failure.detail,
            }));
            finish_job(Err(summary), cancelled, events);
        }
    }
}

struct LoadJobListener {
    events: async_channel::Sender<JobEvent>,
}

impl LogListener for LoadJobListener {
    fn on_message(&self, message: &str) {
        if !message.trim().is_empty() {
            let _ = self
                .events
                .send_blocking(JobEvent::Load(LoadEvent::LogLine(message.to_owned())));
        }
    }

    fn on_error(&self, message: &str) {
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::LogLine(format!(
                "ERROR: {message}"
            ))));
    }

    fn on_success(&self, message: &str) {
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::LogLine(message.to_owned())));
    }

    fn on_stage(&self, stage: LoadStage) {
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::Stage(stage)));
    }

    fn on_flash_id(&self, id: u32) {
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::FlashId(id)));
    }

    fn on_warning(&self, message: &str) {
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::Warning(message.to_owned())));
    }

    fn start_progress(&self, _task_name: &str, total: u64) -> Box<dyn ProgressBarHandle> {
        let total = total.max(1);
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::Progress { current: 0, total }));
        Box::new(LoadJobProgressBar {
            events: self.events.clone(),
            total,
            current: 0,
            last_sent_at: Instant::now() - Duration::from_secs(1),
            finished: false,
        })
    }
}

struct LoadJobProgressBar {
    events: async_channel::Sender<JobEvent>,
    total: u64,
    current: u64,
    last_sent_at: Instant,
    finished: bool,
}

impl LoadJobProgressBar {
    fn report_progress(&mut self, force: bool) {
        if !force && self.last_sent_at.elapsed() < Duration::from_millis(32) {
            return;
        }
        self.last_sent_at = Instant::now();
        let current = self.current.min(self.total);
        let _ = self
            .events
            .send_blocking(JobEvent::Load(LoadEvent::Progress {
                current,
                total: self.total,
            }));
    }
}

impl ProgressBarHandle for LoadJobProgressBar {
    fn step(&mut self) {
        self.step_by(1);
    }

    fn step_by(&mut self, n: u64) {
        self.current = self.current.saturating_add(n);
        self.report_progress(false);
    }

    fn step_to(&mut self, pos: u64) {
        self.current = pos;
        self.report_progress(false);
    }

    fn finish(&mut self) {
        if !self.finished {
            self.current = self.total;
            self.report_progress(true);
            self.finished = true;
        }
    }
}

impl Drop for LoadJobProgressBar {
    fn drop(&mut self) {
        self.finish();
    }
}

struct JobLogListenerGuard;

impl Drop for JobLogListenerGuard {
    fn drop(&mut self) {
        set_log_listener(None);
    }
}
