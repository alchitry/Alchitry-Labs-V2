use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_build::board_bitstream_path;
use alchitry_interface::{
    LoadStage, LogListener, ProgressBarHandle, UsbBackend, UsbUtil, erase, erase_with_backend,
    load_file, load_file_with_backend, prepare_bitstream, set_log_listener,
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

        let bitstream_path = if target == LoadTarget::Erase {
            None
        } else {
            let build_dir = info
                .path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("build");
            Some(board_bitstream_path(build_dir, board))
        };

        execute_board_load(
            board,
            0,
            bitstream_path.as_deref(),
            target,
            None,
            true,
            cancelled,
            events,
        )
    })();

    dispatch_load_result(result, cancelled, events);
}

pub(super) fn run_load_bin(
    board: Board,
    board_index: usize,
    bitstream_path: Option<&Path>,
    target: LoadTarget,
    backend: Option<UsbBackend>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
    let result = execute_board_load(
        board,
        board_index,
        bitstream_path,
        target,
        backend,
        false,
        cancelled,
        events,
    );
    dispatch_load_result(result, cancelled, events);
}

#[allow(clippy::too_many_arguments)]
fn execute_board_load(
    board: Board,
    board_index: usize,
    bitstream_path: Option<&Path>,
    target: LoadTarget,
    backend: Option<UsbBackend>,
    from_project: bool,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) -> Result<String, LoadFailure> {
    if cancelled.load(Ordering::Acquire) {
        return Err(LoadFailure {
            kind: LoadFailureKind::Other,
            title: "Load cancelled".to_owned(),
            summary: "Load was cancelled.".to_owned(),
            detail: None,
        });
    }

    let (file_name, total_bytes, preflight_error) = if target == LoadTarget::Erase {
        (None, None, None)
    } else if let Some(path) = bitstream_path {
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let (total_bytes, preflight_error) = if path.is_file() {
            match std::fs::read(path) {
                Ok(bytes) => match prepare_bitstream(board, &bytes, Some(path)) {
                    Ok(prepared) => (Some(prepared.payload.len() as u64), None),
                    Err(err) => (Some(bytes.len() as u64), Some(err.to_string())),
                },
                Err(err) => (
                    std::fs::metadata(path).ok().map(|meta| meta.len()),
                    Some(err.to_string()),
                ),
            }
        } else {
            (None, None)
        };
        (file_name, total_bytes, preflight_error)
    } else {
        (None, None, None)
    };

    let _ = events.send_blocking(JobEvent::Load(LoadEvent::Started {
        board: Some(board),
        target,
        file_name,
        total_bytes,
    }));

    if target == LoadTarget::Ram && board.family() == FpgaFamily::Ice40 {
        return Err(LoadFailure {
            kind: LoadFailureKind::UnsupportedRam,
            title: "RAM load unsupported".to_owned(),
            summary: format!("Loading {board} to RAM is not supported; load it to flash instead."),
            detail: None,
        });
    }

    if target != LoadTarget::Erase {
        let Some(path) = bitstream_path else {
            return Err(LoadFailure {
                kind: LoadFailureKind::MissingBitstream,
                title: "Missing bitstream".to_owned(),
                summary: "Select a .bit or .bin bitstream file before loading.".to_owned(),
                detail: None,
            });
        };
        if !path.is_file() {
            return Err(LoadFailure {
                kind: LoadFailureKind::MissingBitstream,
                title: if from_project {
                    "No bitstream built"
                } else {
                    "Bitstream not found"
                }
                .to_owned(),
                summary: if from_project {
                    format!(
                        "Bitstream not found at {}. Build the project first.",
                        path.display()
                    )
                } else {
                    format!("Bitstream not found at {}.", path.display())
                },
                detail: None,
            });
        }
        if let Some(error) = preflight_error {
            return Err(LoadFailure {
                kind: LoadFailureKind::Other,
                title: "Invalid bitstream".to_owned(),
                summary: error.clone(),
                detail: Some(error),
            });
        }
    }

    let _ = events.send_blocking(JobEvent::Load(LoadEvent::Stage(LoadStage::DetectingBoard)));
    let attached_boards = match backend {
        Some(backend) => UsbUtil::try_detect_attached_boards_with_backend(backend),
        None => UsbUtil::try_detect_attached_boards(),
    }
    .map_err(|error| LoadFailure {
        kind: LoadFailureKind::Hardware,
        title: "USB detection failed".to_owned(),
        summary: format!("Could not detect attached boards: {error}"),
        detail: Some(error.to_string()),
    })?;
    if !attached_boards
        .get(&Some(board))
        .is_some_and(|count| *count > board_index)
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
        LoadTarget::Ram => {
            let path = bitstream_path.ok_or_else(|| LoadFailure {
                kind: LoadFailureKind::MissingBitstream,
                title: "Missing bitstream".to_owned(),
                summary: "Missing bitstream path.".to_owned(),
                detail: None,
            })?;
            match backend {
                Some(backend) => load_file_with_backend(board, board_index, path, false, backend),
                None => load_file(board, board_index, path, false),
            }
        }
        LoadTarget::Flash => {
            let path = bitstream_path.ok_or_else(|| LoadFailure {
                kind: LoadFailureKind::MissingBitstream,
                title: "Missing bitstream".to_owned(),
                summary: "Missing bitstream path.".to_owned(),
                detail: None,
            })?;
            match backend {
                Some(backend) => load_file_with_backend(board, board_index, path, true, backend),
                None => load_file(board, board_index, path, true),
            }
        }
        LoadTarget::Erase => match backend {
            Some(backend) => erase_with_backend(board, board_index, backend),
            None => erase(board, board_index),
        },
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
}

fn dispatch_load_result(
    result: Result<String, LoadFailure>,
    cancelled: &AtomicBool,
    events: &async_channel::Sender<JobEvent>,
) {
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

#[cfg(test)]
mod tests {
    use alchitry_interface::{LoadStage, LogListener};

    use super::{JobEvent, LoadEvent, LoadJobListener};

    fn drain_load_events(rx: &async_channel::Receiver<JobEvent>) -> Vec<LoadEvent> {
        let mut events = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let JobEvent::Load(load_event) = event {
                events.push(load_event);
            }
        }
        events
    }

    #[test]
    fn load_job_progress_bar_clamps_total_and_current_is_idempotent_and_finishes_on_drop() {
        let (tx, rx) = async_channel::unbounded();
        let listener = LoadJobListener { events: tx };

        // total == 0 is clamped to 1, and Drop calls finish().
        {
            let mut bar = listener.start_progress("Erase", 0);
            bar.step_to(99);
            // step_to above total clamps current to total (1).
        }
        let events = drain_load_events(&rx);
        assert!(matches!(
            events.first(),
            Some(LoadEvent::Progress {
                current: 0,
                total: 1
            })
        ));
        assert!(matches!(
            events.last(),
            Some(LoadEvent::Progress {
                current: 1,
                total: 1
            })
        ));

        // Explicit finish() is idempotent and does not emit again on Drop.
        {
            let mut bar = listener.start_progress("Program", 10);
            let _ = drain_load_events(&rx);
            bar.finish();
            bar.finish();
        }
        let events = drain_load_events(&rx);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            LoadEvent::Progress {
                current: 10,
                total: 10
            }
        ));
    }

    #[test]
    fn load_job_listener_skips_blank_messages_prefixes_errors_and_forwards_events() {
        let (tx, rx) = async_channel::unbounded();
        let listener = LoadJobListener { events: tx };

        listener.on_message("   \n\t ");
        listener.on_message("Erasing sectors");
        listener.on_error("verify mismatch");
        listener.on_success("Done");
        listener.on_stage(LoadStage::ReadingFlashId);
        listener.on_flash_id(0xef4018);
        listener.on_warning("slow USB transfer");

        let events = drain_load_events(&rx);
        assert_eq!(events.len(), 6);
        assert!(matches!(
            &events[0],
            LoadEvent::LogLine(line) if line == "Erasing sectors"
        ));
        assert!(matches!(
            &events[1],
            LoadEvent::LogLine(line) if line == "ERROR: verify mismatch"
        ));
        assert!(matches!(
            &events[2],
            LoadEvent::LogLine(line) if line == "Done"
        ));
        assert!(matches!(
            &events[3],
            LoadEvent::Stage(LoadStage::ReadingFlashId)
        ));
        assert!(matches!(&events[4], LoadEvent::FlashId(0xef4018)));
        assert!(matches!(
            &events[5],
            LoadEvent::Warning(msg) if msg == "slow USB transfer"
        ));
    }
}
