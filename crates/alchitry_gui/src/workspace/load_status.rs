use std::time::{Duration, Instant};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_interface::LoadStage;

use crate::services::jobs::{LoadEvent, LoadFailureKind, LoadTarget};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadStageKind {
    DetectingBoard,
    CheckingIdcode,
    LoadingBridge,
    ReadingFlashId,
    ErasingFlash,
    ProgrammingFlash,
    LoadingRam,
    ResettingFpga,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StageStatus {
    Pending,
    Active,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadStageEntry {
    pub(crate) kind: LoadStageKind,
    pub(crate) label: String,
    pub(crate) meta: Option<String>,
    pub(crate) status: StageStatus,
    pub(crate) progress: Option<(u64, u64)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoadOutcome {
    Running,
    Succeeded {
        message: String,
    },
    Failed {
        kind: LoadFailureKind,
        title: String,
        summary: String,
        detail: Option<String>,
    },
    Cancelled,
}

#[derive(Clone, Debug)]
pub(crate) struct LoadUiState {
    pub(crate) board: Option<Board>,
    pub(crate) target: LoadTarget,
    pub(crate) file_name: Option<String>,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) flash_id: Option<u32>,
    pub(crate) started_at: Instant,
    pub(crate) finished_at: Option<Instant>,
    pub(crate) stages: Vec<LoadStageEntry>,
    pub(crate) outcome: LoadOutcome,
    pub(crate) warnings: Vec<String>,
    pub(crate) log_lines: Vec<String>,
    pub(crate) popover_open: bool,
    pub(crate) animation_phase: f32,
}

impl LoadUiState {
    pub(crate) fn new_starting(board: Option<Board>, target: LoadTarget) -> Self {
        let mut stages = initial_stages(board, target);
        if let Some(first) = stages.first_mut() {
            first.status = StageStatus::Active;
        }
        Self {
            board,
            target,
            file_name: None,
            total_bytes: None,
            flash_id: None,
            started_at: Instant::now(),
            finished_at: None,
            stages,
            outcome: LoadOutcome::Running,
            warnings: Vec::new(),
            log_lines: Vec::new(),
            popover_open: true,
            animation_phase: 0.0,
        }
    }

    pub(crate) fn apply_event(&mut self, event: LoadEvent) {
        match event {
            LoadEvent::Started {
                board,
                target,
                file_name,
                total_bytes,
            } => {
                let board_changed = self.board != board || self.target != target;
                self.board = board;
                self.target = target;
                self.file_name = file_name;
                self.total_bytes = total_bytes;
                if board_changed {
                    self.stages = initial_stages(board, target);
                    if let Some(first) = self.stages.first_mut() {
                        first.status = StageStatus::Active;
                    }
                }
                if let Some(bytes) = total_bytes {
                    let meta = format_bytes(bytes);
                    for stage in &mut self.stages {
                        if matches!(
                            stage.kind,
                            LoadStageKind::ProgrammingFlash | LoadStageKind::LoadingRam
                        ) {
                            stage.meta = Some(meta.clone());
                        }
                    }
                }
            }
            LoadEvent::Stage(stage) => {
                self.enter_stage(stage);
            }
            LoadEvent::Progress { current, total } => {
                let total = total.max(1);
                let current = current.min(total);
                if let Some(active) = self
                    .stages
                    .iter_mut()
                    .find(|stage| stage.status == StageStatus::Active)
                {
                    active.progress = Some((current, total));
                }
            }
            LoadEvent::FlashId(id) => {
                self.flash_id = Some(id);
                let formatted = format_flash_id(id);
                if let Some(stage) = self
                    .stages
                    .iter_mut()
                    .find(|stage| stage.kind == LoadStageKind::ReadingFlashId)
                {
                    stage.meta = Some(formatted);
                }
            }
            LoadEvent::Warning(warning) => {
                self.warnings.push(warning.clone());
                self.log_lines.push(format!("WARNING: {warning}"));
            }
            LoadEvent::LogLine(line) => {
                self.log_lines.push(line);
                if self.log_lines.len() > 200 {
                    let excess = self.log_lines.len() - 200;
                    self.log_lines.drain(0..excess);
                }
            }
            LoadEvent::Succeeded { message } => {
                for stage in &mut self.stages {
                    if let Some((_, total)) = stage.progress {
                        stage.progress = Some((total, total));
                    }
                    stage.status = StageStatus::Done;
                }
                self.finished_at = Some(Instant::now());
                self.outcome = LoadOutcome::Succeeded { message };
                self.popover_open = !self.warnings.is_empty();
            }
            LoadEvent::Failed {
                kind,
                title,
                summary,
                detail,
            } => {
                if let Some(active) = self
                    .stages
                    .iter_mut()
                    .find(|stage| stage.status == StageStatus::Active)
                {
                    active.status = StageStatus::Failed;
                }
                self.finished_at = Some(Instant::now());
                self.outcome = LoadOutcome::Failed {
                    kind,
                    title,
                    summary,
                    detail,
                };
                self.popover_open = true;
            }
            LoadEvent::Cancelled => {
                if let Some(active) = self
                    .stages
                    .iter_mut()
                    .find(|stage| stage.status == StageStatus::Active)
                {
                    active.status = StageStatus::Pending;
                }
                self.finished_at = Some(Instant::now());
                self.outcome = LoadOutcome::Cancelled;
                self.popover_open = false;
            }
        }
    }

    fn enter_stage(&mut self, stage: LoadStage) {
        let kind = stage_kind(&stage);
        let (label, meta) = describe_stage(&stage, self.target);
        let index = match self.stages.iter().position(|entry| entry.kind == kind) {
            Some(index) => index,
            None => {
                let insert_at = self
                    .stages
                    .iter()
                    .position(|entry| entry.kind == LoadStageKind::ResettingFpga)
                    .unwrap_or(self.stages.len());
                self.stages.insert(
                    insert_at,
                    LoadStageEntry {
                        kind,
                        label: label.clone(),
                        meta: meta.clone(),
                        status: StageStatus::Pending,
                        progress: None,
                    },
                );
                insert_at
            }
        };

        for (i, entry) in self.stages.iter_mut().enumerate() {
            if i < index {
                if let Some((_, total)) = entry.progress {
                    entry.progress = Some((total, total));
                }
                entry.status = StageStatus::Done;
            } else if i == index {
                entry.label = label.clone();
                if meta.is_some() {
                    entry.meta = meta.clone();
                }
                entry.status = StageStatus::Active;
                entry.progress = None;
            } else {
                entry.status = StageStatus::Pending;
            }
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        matches!(self.outcome, LoadOutcome::Running)
    }

    pub(crate) fn can_cancel(&self) -> bool {
        self.is_running()
            && self
                .active_stage()
                .is_none_or(|(_, stage)| stage.kind == LoadStageKind::DetectingBoard)
    }

    pub(crate) fn is_preflight_failure(&self) -> bool {
        matches!(
            self.outcome,
            LoadOutcome::Failed {
                kind: LoadFailureKind::NoBoard
                    | LoadFailureKind::MissingBitstream
                    | LoadFailureKind::UnsupportedRam
                    | LoadFailureKind::NoBoardSelected,
                ..
            }
        )
    }

    pub(crate) fn active_stage(&self) -> Option<(usize, &LoadStageEntry)> {
        self.stages
            .iter()
            .enumerate()
            .find(|(_, stage)| stage.status == StageStatus::Active)
    }

    pub(crate) fn elapsed(&self) -> Duration {
        let end = self.finished_at.unwrap_or_else(Instant::now);
        end.saturating_duration_since(self.started_at)
    }

    pub(crate) fn header_title(&self) -> String {
        match &self.outcome {
            LoadOutcome::Running => match self.target {
                LoadTarget::Flash => "Loading to Flash".to_owned(),
                LoadTarget::Ram => "Loading to RAM".to_owned(),
                LoadTarget::Erase => "Erasing Flash".to_owned(),
            },
            LoadOutcome::Succeeded { .. } => match self.target {
                LoadTarget::Flash => "Loaded to Flash".to_owned(),
                LoadTarget::Ram => "Loaded to RAM".to_owned(),
                LoadTarget::Erase => "Flash Erased".to_owned(),
            },
            LoadOutcome::Failed { title, .. } => title.clone(),
            LoadOutcome::Cancelled => "Load Cancelled".to_owned(),
        }
    }

    pub(crate) fn pill_label(&self) -> String {
        match &self.outcome {
            LoadOutcome::Running => self
                .active_stage()
                .map(|(_, stage)| stage.label.clone())
                .unwrap_or_else(|| self.header_title()),
            LoadOutcome::Succeeded { .. } => match self.target {
                LoadTarget::Flash => "Loaded to flash".to_owned(),
                LoadTarget::Ram => "Loaded to RAM".to_owned(),
                LoadTarget::Erase => "Flash erased".to_owned(),
            },
            LoadOutcome::Failed { kind, .. } => match kind {
                LoadFailureKind::NoBoard => "No board found".to_owned(),
                LoadFailureKind::MissingBitstream => "Build required".to_owned(),
                LoadFailureKind::UnsupportedRam => "RAM unsupported".to_owned(),
                LoadFailureKind::NoBoardSelected => "No board selected".to_owned(),
                LoadFailureKind::Hardware | LoadFailureKind::Other => match self.target {
                    LoadTarget::Erase => "Erase failed".to_owned(),
                    LoadTarget::Flash | LoadTarget::Ram => "Load failed".to_owned(),
                },
            },
            LoadOutcome::Cancelled => "Load cancelled".to_owned(),
        }
    }

    pub(crate) fn advance_animation(&mut self, delta: f32) {
        self.animation_phase = (self.animation_phase + delta) % 1.0;
    }
}

pub(crate) fn initial_stages(board: Option<Board>, target: LoadTarget) -> Vec<LoadStageEntry> {
    let stage = |kind: LoadStageKind, label: &str| LoadStageEntry {
        kind,
        label: label.to_owned(),
        meta: None,
        status: StageStatus::Pending,
        progress: None,
    };

    let Some(board) = board else {
        return vec![stage(LoadStageKind::DetectingBoard, "Detect board")];
    };

    match (board.family(), target) {
        (FpgaFamily::Artix7, LoadTarget::Flash) => {
            let mut stages = vec![
                stage(LoadStageKind::DetectingBoard, "Detect board"),
                stage(LoadStageKind::CheckingIdcode, "Check IDCODE"),
                stage(LoadStageKind::LoadingBridge, "Load JTAG bridge"),
            ];
            if !matches!(board, Board::Au | Board::AuPlus) {
                stages.push(stage(LoadStageKind::ReadingFlashId, "Read flash ID"));
            }
            stages.push(stage(LoadStageKind::ErasingFlash, "Erase flash"));
            stages.push(stage(LoadStageKind::ProgrammingFlash, "Program flash"));
            stages.push(stage(LoadStageKind::ResettingFpga, "Reset & boot FPGA"));
            stages
        }
        (FpgaFamily::Artix7, LoadTarget::Ram) => vec![
            stage(LoadStageKind::DetectingBoard, "Detect board"),
            stage(LoadStageKind::CheckingIdcode, "Check IDCODE"),
            stage(LoadStageKind::LoadingRam, "Stream bitstream to RAM"),
            stage(LoadStageKind::ResettingFpga, "Start FPGA"),
        ],
        (FpgaFamily::Artix7, LoadTarget::Erase) => {
            let mut stages = vec![
                stage(LoadStageKind::DetectingBoard, "Detect board"),
                stage(LoadStageKind::LoadingBridge, "Load JTAG bridge"),
            ];
            if !matches!(board, Board::Au | Board::AuPlus) {
                stages.push(stage(LoadStageKind::ReadingFlashId, "Read flash ID"));
            }
            stages.push(stage(LoadStageKind::ErasingFlash, "Erase entire flash"));
            stages.push(stage(LoadStageKind::ResettingFpga, "Reset FPGA"));
            stages
        }
        (FpgaFamily::Ice40, LoadTarget::Flash) => vec![
            stage(LoadStageKind::DetectingBoard, "Detect board"),
            stage(LoadStageKind::ReadingFlashId, "Read flash ID"),
            stage(LoadStageKind::ErasingFlash, "Erase flash"),
            stage(LoadStageKind::ProgrammingFlash, "Program flash"),
            stage(LoadStageKind::ResettingFpga, "Release reset & boot"),
        ],
        (FpgaFamily::Ice40, LoadTarget::Erase) => vec![
            stage(LoadStageKind::DetectingBoard, "Detect board"),
            stage(LoadStageKind::ReadingFlashId, "Read flash ID"),
            stage(LoadStageKind::ErasingFlash, "Erase entire flash"),
            stage(LoadStageKind::ResettingFpga, "Release reset"),
        ],
        (FpgaFamily::Ice40, LoadTarget::Ram) => {
            vec![stage(LoadStageKind::DetectingBoard, "Detect board")]
        }
    }
}

fn stage_kind(stage: &LoadStage) -> LoadStageKind {
    match stage {
        LoadStage::DetectingBoard => LoadStageKind::DetectingBoard,
        LoadStage::CheckingIdcode => LoadStageKind::CheckingIdcode,
        LoadStage::LoadingBridge { .. } => LoadStageKind::LoadingBridge,
        LoadStage::ReadingFlashId => LoadStageKind::ReadingFlashId,
        LoadStage::ErasingFlash { .. } => LoadStageKind::ErasingFlash,
        LoadStage::ProgrammingFlash { .. } => LoadStageKind::ProgrammingFlash,
        LoadStage::LoadingRam { .. } => LoadStageKind::LoadingRam,
        LoadStage::ResettingFpga => LoadStageKind::ResettingFpga,
    }
}

fn describe_stage(stage: &LoadStage, target: LoadTarget) -> (String, Option<String>) {
    match stage {
        LoadStage::DetectingBoard => ("Detect board".to_owned(), None),
        LoadStage::CheckingIdcode => ("Check IDCODE".to_owned(), None),
        LoadStage::LoadingBridge { total_bytes } => (
            "Load JTAG bridge".to_owned(),
            (*total_bytes > 0).then(|| format_bytes(*total_bytes)),
        ),
        LoadStage::ReadingFlashId => ("Read flash ID".to_owned(), None),
        LoadStage::ErasingFlash {
            sectors: Some(sectors),
            sector_size_bytes: Some(sector_size),
        } => {
            let kb = sector_size / 1024;
            let total = (*sectors as u64).saturating_mul(*sector_size);
            (
                format!("Erase {sectors} × {kb} KB sectors"),
                Some(format_bytes(total)),
            )
        }
        LoadStage::ErasingFlash { .. } => (
            "Erase entire flash".to_owned(),
            Some("Bulk erase".to_owned()),
        ),
        LoadStage::ProgrammingFlash { total_bytes } => (
            "Program flash".to_owned(),
            (*total_bytes > 0).then(|| format_bytes(*total_bytes)),
        ),
        LoadStage::LoadingRam { total_bytes } => (
            "Stream bitstream to RAM".to_owned(),
            (*total_bytes > 0).then(|| format_bytes(*total_bytes)),
        ),
        LoadStage::ResettingFpga => {
            let label = match target {
                LoadTarget::Ram => "Start FPGA",
                LoadTarget::Flash => "Reset & boot FPGA",
                LoadTarget::Erase => "Reset FPGA",
            };
            (label.to_owned(), None)
        }
    }
}

pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{bytes} B")
    }
}

pub(crate) fn format_flash_id(id: u32) -> String {
    match id & 0x00FF_FFFF {
        0x00EF_4016 => "W25Q32JV (0xEF4016)".to_owned(),
        0x00BF_2642 => "SST26VF032B (0xBF2642)".to_owned(),
        other if id <= 0x00FF_FFFF => format!("0x{other:06X}"),
        _ => format!("0x{id:08X}"),
    }
}

pub(crate) fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs_f32();
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else {
        format!("{secs:.0}s")
    }
}

#[cfg(test)]
mod tests {
    use alchitry_boards::Board;
    use alchitry_interface::LoadStage;

    use super::{
        LoadOutcome, LoadStageKind, LoadUiState, StageStatus, format_bytes, format_flash_id,
    };
    use crate::services::jobs::{LoadEvent, LoadFailureKind, LoadTarget};

    #[test]
    fn xilinx_flash_stage_progression_marks_previous_done_and_updates_progress() {
        let mut state = LoadUiState::new_starting(Some(Board::AuV2T35), LoadTarget::Flash);
        assert_eq!(state.stages[0].kind, LoadStageKind::DetectingBoard);
        assert_eq!(state.stages[0].status, StageStatus::Active);

        state.apply_event(LoadEvent::Stage(LoadStage::CheckingIdcode));
        assert_eq!(state.stages[0].status, StageStatus::Done);
        assert_eq!(state.stages[1].status, StageStatus::Active);

        state.apply_event(LoadEvent::Stage(LoadStage::ReadingFlashId));
        state.apply_event(LoadEvent::FlashId(0x00EF_4016));
        let id_stage = state
            .stages
            .iter()
            .find(|s| s.kind == LoadStageKind::ReadingFlashId)
            .unwrap();
        assert_eq!(id_stage.meta.as_deref(), Some("W25Q32JV (0xEF4016)"));

        state.apply_event(LoadEvent::Stage(LoadStage::ErasingFlash {
            sectors: Some(12),
            sector_size_bytes: Some(4096),
        }));
        let erase_stage = state
            .stages
            .iter()
            .find(|s| s.kind == LoadStageKind::ErasingFlash)
            .unwrap();
        assert_eq!(erase_stage.label, "Erase 12 × 4 KB sectors");
        assert_eq!(erase_stage.status, StageStatus::Active);

        state.apply_event(LoadEvent::Stage(LoadStage::ProgrammingFlash {
            total_bytes: 2048,
        }));
        state.apply_event(LoadEvent::Progress {
            current: 1024,
            total: 2048,
        });
        state.advance_animation(0.25);
        assert!((state.animation_phase - 0.25).abs() < f32::EPSILON);
        let prog = state
            .stages
            .iter()
            .find(|s| s.kind == LoadStageKind::ProgrammingFlash)
            .unwrap();
        assert_eq!(prog.progress, Some((1024, 2048)));

        state.apply_event(LoadEvent::Succeeded {
            message: "Loaded Alchitry Au V2 35T to flash.".to_owned(),
        });
        assert!(state.stages.iter().all(|s| s.status == StageStatus::Done));
        assert!(matches!(state.outcome, LoadOutcome::Succeeded { .. }));
        assert!(!state.popover_open);
    }

    #[test]
    fn failure_opens_popover_and_marks_active_stage_failed() {
        let mut state = LoadUiState::new_starting(Some(Board::CuV2), LoadTarget::Flash);
        assert!(state.popover_open);
        state.popover_open = false;

        state.apply_event(LoadEvent::Stage(LoadStage::ErasingFlash {
            sectors: Some(2),
            sector_size_bytes: Some(65536),
        }));
        state.apply_event(LoadEvent::Failed {
            kind: LoadFailureKind::Hardware,
            title: "Flash programming failed".to_owned(),
            summary: "Timed out".to_owned(),
            detail: Some("Timeout reading status".to_owned()),
        });
        assert!(state.popover_open);
        assert!(!state.is_preflight_failure());
        let failed = state
            .stages
            .iter()
            .find(|s| s.kind == LoadStageKind::ErasingFlash)
            .unwrap();
        assert_eq!(failed.status, StageStatus::Failed);
    }

    #[test]
    fn formatting_helpers_are_readable() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(4096), "4 KB");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.00 MB");
        assert_eq!(format_flash_id(0x00EF_4016), "W25Q32JV (0xEF4016)");
        assert_eq!(format_flash_id(0x00BF_2642), "SST26VF032B (0xBF2642)");
        assert_eq!(format_flash_id(0x0012_3456), "0x123456");
    }

    #[test]
    fn stage_lists_match_ram_erase_and_ice40_flash_targets() {
        let ram = LoadUiState::new_starting(Some(Board::AuV2T35), LoadTarget::Ram);
        let ram_kinds: Vec<LoadStageKind> = ram.stages.iter().map(|s| s.kind).collect();
        assert_eq!(
            ram_kinds,
            vec![
                LoadStageKind::DetectingBoard,
                LoadStageKind::CheckingIdcode,
                LoadStageKind::LoadingRam,
                LoadStageKind::ResettingFpga,
            ]
        );

        let erase_au = LoadUiState::new_starting(Some(Board::Au), LoadTarget::Erase);
        let erase_au_kinds: Vec<LoadStageKind> = erase_au.stages.iter().map(|s| s.kind).collect();
        assert_eq!(
            erase_au_kinds,
            vec![
                LoadStageKind::DetectingBoard,
                LoadStageKind::LoadingBridge,
                LoadStageKind::ErasingFlash,
                LoadStageKind::ResettingFpga,
            ]
        );

        let erase_v2 = LoadUiState::new_starting(Some(Board::AuV2T35), LoadTarget::Erase);
        assert!(
            erase_v2
                .stages
                .iter()
                .any(|s| s.kind == LoadStageKind::ReadingFlashId)
        );

        let ice40_flash = LoadUiState::new_starting(Some(Board::Cu), LoadTarget::Flash);
        let ice40_kinds: Vec<LoadStageKind> = ice40_flash.stages.iter().map(|s| s.kind).collect();
        assert_eq!(
            ice40_kinds,
            vec![
                LoadStageKind::DetectingBoard,
                LoadStageKind::ReadingFlashId,
                LoadStageKind::ErasingFlash,
                LoadStageKind::ProgrammingFlash,
                LoadStageKind::ResettingFpga,
            ]
        );
    }

    #[test]
    fn is_preflight_failure_classifies_all_failure_kinds() {
        for (kind, expected) in [
            (LoadFailureKind::NoBoard, true),
            (LoadFailureKind::MissingBitstream, true),
            (LoadFailureKind::UnsupportedRam, true),
            (LoadFailureKind::NoBoardSelected, true),
            (LoadFailureKind::Hardware, false),
            (LoadFailureKind::Other, false),
        ] {
            let mut state = LoadUiState::new_starting(Some(Board::AuV2T35), LoadTarget::Flash);
            state.apply_event(LoadEvent::Failed {
                kind,
                title: "err".to_owned(),
                summary: "err".to_owned(),
                detail: None,
            });
            assert_eq!(state.is_preflight_failure(), expected, "kind={kind:?}");
        }
    }

    #[test]
    fn cancelled_warning_and_log_line_events_update_state_and_cap_log_history() {
        let mut state = LoadUiState::new_starting(Some(Board::AuV2T35), LoadTarget::Flash);
        state.apply_event(LoadEvent::Warning("slow clock".to_owned()));
        assert_eq!(state.warnings, vec!["slow clock"]);
        assert_eq!(state.log_lines, vec!["WARNING: slow clock"]);

        for i in 0..210 {
            state.apply_event(LoadEvent::LogLine(format!("line {i}")));
        }
        assert_eq!(state.log_lines.len(), 200);
        assert_eq!(state.log_lines.first().map(String::as_str), Some("line 10"));
        assert_eq!(state.log_lines.last().map(String::as_str), Some("line 209"));

        // Succeeded with warnings keeps the popover open.
        state.apply_event(LoadEvent::Succeeded {
            message: "ok".to_owned(),
        });
        assert!(state.popover_open);

        // Cancelled resets active stage to pending and closes popover.
        let mut cancelling = LoadUiState::new_starting(Some(Board::AuV2T35), LoadTarget::Flash);
        cancelling.apply_event(LoadEvent::Cancelled);
        assert_eq!(cancelling.outcome, LoadOutcome::Cancelled);
        assert!(!cancelling.popover_open);
        assert_eq!(cancelling.stages[0].status, StageStatus::Pending);
        assert_eq!(cancelling.pill_label(), "Load cancelled");
    }
}
