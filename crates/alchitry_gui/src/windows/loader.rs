#[cfg(not(test))]
use std::time::Duration;
#[cfg(test)]
use std::{cell::RefCell, rc::Rc};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::SystemTime,
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_interface::{
    BoardHardwareExt, UsbBackend, UsbUtil, XilinxBitHeader, bit_part_matches_board, has_d2xx,
    has_libusb, is_bit_path, is_xilinx_bit, parse_xilinx_bit, preferred_backend,
};
use gpui_kit::{
    base::{Disableable, StyledExt, TestSupportExt},
    component::{
        ActiveTheme, Colorize, Icon, TitleBar,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        tooltip::Tooltip,
    },
    prelude::FluentBuilder as _,
    *,
};
use rfd::AsyncFileDialog;

use crate::{
    services::{
        jobs::{JobControl, JobEvent, JobHandle, LoadTarget},
        settings::{
            AppWindowMode, SavedWindowBounds, SavedWindowMode, SettingsStore, ToolSettings,
        },
    },
    theme::LabsTheme,
    ui::{
        AlchitryDialogOptions, MultiSlider, MultiSliderOption, SmoothScrollHandle, card,
        modal_backdrop, multi_slider_compact, open_alchitry_dialog, path_input_state,
        smooth_vertical_scroll_region,
        svg_image::{SvgSource, svg_image},
        titlebar_close_button, toolbar_action_button, toolbar_icon_button,
    },
    windows::SettingsWindow,
    workspace::{
        load_status::{
            LoadOutcome, LoadStageEntry, LoadStageKind, LoadUiState, StageStatus, format_bytes,
            format_duration, initial_stages,
        },
        open_labs_window, saved_window_bounds,
        shortcuts::apply_keybindings,
        toolbar::app_window_title,
    },
};

static LOGO_SVG: LazyLock<SvgSource> = LazyLock::new(|| {
    SvgSource::from(include_bytes!("../../assets/icons/alchitry_icon.svg").as_slice())
});

pub(crate) const LOADER_DEFAULT_WIDTH: f32 = 660.0;
pub(crate) const LOADER_DEFAULT_HEIGHT: f32 = 630.0;
pub(crate) const LOADER_MIN_WIDTH: f32 = 480.0;
pub(crate) const LOADER_MIN_HEIGHT: f32 = 360.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IndexedBoard {
    pub(crate) board: Board,
    pub(crate) index: usize,
}

impl IndexedBoard {
    pub(crate) fn display_label(self, counts: &HashMap<Board, usize>) -> String {
        if counts.get(&self.board).copied().unwrap_or(0) > 1 {
            format!("{} [{}]", self.board.name(), self.index)
        } else {
            self.board.name().to_owned()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BitstreamFormat {
    Bin {
        bytes: u64,
    },
    Bit {
        payload_bytes: u64,
        header: XilinxBitHeader,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BitstreamFileState {
    Empty,
    WrongExtension,
    NotFound,
    Invalid(String),
    Valid(BitstreamFormat),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BitstreamValidation {
    Empty,
    WrongExtension,
    NotFound,
    Invalid(String),
    UnsupportedOnBoard(String),
    PartMismatch(String),
    Valid(BitstreamFormat),
}

impl BitstreamValidation {
    fn is_valid(&self) -> bool {
        matches!(self, Self::Valid(_))
    }

    fn error_message(&self) -> Option<String> {
        match self {
            Self::Empty => Some("Select a valid .bit or .bin file first.".to_owned()),
            Self::WrongExtension => Some("Expected a .bit or .bin file.".to_owned()),
            Self::NotFound => Some("Selected bitstream file was not found.".to_owned()),
            Self::Invalid(msg) | Self::UnsupportedOnBoard(msg) | Self::PartMismatch(msg) => {
                Some(msg.clone())
            }
            Self::Valid(_) => None,
        }
    }
}

struct CachedBitstreamProbe {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    state: BitstreamFileState,
}

fn is_bitstream_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("bit") || ext.eq_ignore_ascii_case("bin"))
}

fn probe_bitstream_path(
    raw: &str,
    cache: &mut Option<CachedBitstreamProbe>,
) -> (Option<PathBuf>, BitstreamFileState) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, BitstreamFileState::Empty);
    }
    let path = PathBuf::from(trimmed);
    if !is_bitstream_extension(&path) {
        return (Some(path), BitstreamFileState::WrongExtension);
    }
    let Ok(meta) = std::fs::metadata(&path) else {
        return (Some(path), BitstreamFileState::NotFound);
    };
    if !meta.is_file() {
        return (Some(path), BitstreamFileState::NotFound);
    }
    let len = meta.len();
    let modified = meta.modified().ok();
    if let Some(cached) = cache.as_ref()
        && cached.path == path
        && cached.len == len
        && cached.modified == modified
    {
        return (Some(path), cached.state.clone());
    }

    let state = match std::fs::read(&path) {
        Ok(bytes) => {
            if is_bit_path(&path) || is_xilinx_bit(&bytes) {
                match parse_xilinx_bit(&bytes) {
                    Ok(parsed) => BitstreamFileState::Valid(BitstreamFormat::Bit {
                        payload_bytes: parsed.payload.len() as u64,
                        header: parsed.header,
                    }),
                    Err(error) => BitstreamFileState::Invalid(error.to_string()),
                }
            } else {
                BitstreamFileState::Valid(BitstreamFormat::Bin { bytes: len })
            }
        }
        Err(error) => BitstreamFileState::Invalid(format!("Could not read file: {error}")),
    };

    *cache = Some(CachedBitstreamProbe {
        path: path.clone(),
        len,
        modified,
        state: state.clone(),
    });
    (Some(path), state)
}

fn validate_bitstream_for_board(
    state: &BitstreamFileState,
    selected_board: Option<Board>,
) -> BitstreamValidation {
    match state {
        BitstreamFileState::Empty => BitstreamValidation::Empty,
        BitstreamFileState::WrongExtension => BitstreamValidation::WrongExtension,
        BitstreamFileState::NotFound => BitstreamValidation::NotFound,
        BitstreamFileState::Invalid(msg) => BitstreamValidation::Invalid(msg.clone()),
        BitstreamFileState::Valid(BitstreamFormat::Bin { bytes }) => {
            BitstreamValidation::Valid(BitstreamFormat::Bin { bytes: *bytes })
        }
        BitstreamFileState::Valid(BitstreamFormat::Bit {
            payload_bytes,
            header,
        }) => {
            if let Some(board) = selected_board {
                if !board.is_xilinx() {
                    return BitstreamValidation::UnsupportedOnBoard(format!(
                        ".bit files are not supported on {} (.bin only)",
                        board.name()
                    ));
                }
                match header.part_name.as_deref() {
                    Some(part) if bit_part_matches_board(part, board) => {
                        BitstreamValidation::Valid(BitstreamFormat::Bit {
                            payload_bytes: *payload_bytes,
                            header: header.clone(),
                        })
                    }
                    Some(part) => BitstreamValidation::PartMismatch(format!(
                        "Part mismatch: {part} (expected {})",
                        board.fpga_part()
                    )),
                    None => BitstreamValidation::Invalid(format!(
                        ".bit file missing target part (expected {})",
                        board.fpga_part()
                    )),
                }
            } else if header.part_name.is_none() {
                BitstreamValidation::Invalid(".bit file is missing target part metadata".to_owned())
            } else {
                BitstreamValidation::Valid(BitstreamFormat::Bit {
                    payload_bytes: *payload_bytes,
                    header: header.clone(),
                })
            }
        }
    }
}

fn backend_label(backend: UsbBackend) -> &'static str {
    match backend {
        UsbBackend::D2xx => "D2XX",
        UsbBackend::LibUsb => "libusb",
    }
}

fn recent_chip_label(path: &Path, all_paths: &[PathBuf]) -> String {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let duplicate_name = all_paths
        .iter()
        .filter(|other| other.file_name() == path.file_name())
        .count()
        > 1;
    if duplicate_name
        && let Some(parent_name) = path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy())
    {
        format!("{parent_name}/{file_name}")
    } else {
        file_name
    }
}

fn boards_from_map(
    detected: std::collections::HashMap<Option<Board>, usize>,
) -> (Vec<IndexedBoard>, HashMap<Board, usize>) {
    let mut counts = HashMap::new();
    for (board, count) in detected {
        if let Some(board) = board
            && count > 0
        {
            counts.insert(board, count);
        }
    }
    let mut list = Vec::new();
    for board in alchitry_boards::BOARD_DISPLAY_ORDER {
        if let Some(&count) = counts.get(&board) {
            for index in 0..count {
                list.push(IndexedBoard { board, index });
            }
        }
    }
    (list, counts)
}

#[cfg(test)]
pub(crate) type TestLoaderJobHook =
    Rc<RefCell<dyn FnMut(Board, usize, Option<PathBuf>, LoadTarget, UsbBackend) -> JobHandle>>;

#[cfg(test)]
pub(crate) type TestBoardScanHook =
    Rc<RefCell<dyn FnMut(UsbBackend) -> Result<Vec<IndexedBoard>, String>>>;

pub(crate) struct LoaderWindow {
    pub(crate) settings_store: SettingsStore,
    pub(crate) bin_input: Entity<InputState>,
    _bin_input_subscription: Subscription,
    cached_bitstream_probe: Option<CachedBitstreamProbe>,
    pub(crate) boards: Vec<IndexedBoard>,
    pub(crate) board_counts: HashMap<Board, usize>,
    pub(crate) selected_board: Option<IndexedBoard>,
    pub(crate) usb_backend: UsbBackend,
    pub(crate) active_job: Option<JobControl>,
    pub(crate) load_status: Option<LoadUiState>,
    pub(crate) show_log: bool,
    pub(crate) window_scroll: SmoothScrollHandle,
    pub(crate) status_scroll: SmoothScrollHandle,
    log_scroll: SmoothScrollHandle,
    pub(crate) status_message: String,
    browse_pending: bool,
    pub(crate) dialog_window: Option<AnyWindowHandle>,
    dialog_window_pending: bool,
    switching_window_mode: bool,
    _keystroke_interceptor: Subscription,
    _poll_task: Option<Task<()>>,
    load_animation_task: Option<Task<()>>,
    loader_opened_tracked: bool,
    #[cfg(test)]
    pub(crate) test_load_hook: Option<TestLoaderJobHook>,
    #[cfg(test)]
    pub(crate) test_board_scan_hook: Option<TestBoardScanHook>,
}

impl LoaderWindow {
    pub(crate) fn new(
        initial_bin: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings_store = {
            #[cfg(test)]
            {
                SettingsStore::in_memory(Default::default())
            }
            #[cfg(not(test))]
            {
                SettingsStore::load_default()
            }
        };
        Self::new_with_settings(settings_store, initial_bin, window, cx)
    }

    pub(crate) fn new_with_settings(
        mut settings_store: SettingsStore,
        initial_bin: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        LabsTheme::from_settings(settings_store.settings()).apply(cx);
        apply_keybindings(
            settings_store.settings().keymap,
            &settings_store.settings().shortcuts,
            cx,
        );

        if let Some(ref bitstream) = initial_bin {
            if is_bitstream_extension(bitstream) {
                settings_store.record_loader_recent_file(bitstream.clone());
            } else {
                settings_store.set_loader_bin_file(Some(bitstream.clone()));
            }
        }

        let initial_path =
            initial_bin.or_else(|| settings_store.settings().loader_bin_file.clone());
        let bin_input = path_input_state(
            initial_path.as_deref(),
            "Drop a .bit or .bin file here or click Browse…",
            window,
            cx,
        );

        let bin_input_subscription =
            cx.subscribe(&bin_input, |this, input, event: &InputEvent, cx| {
                if matches!(
                    event,
                    InputEvent::Change | InputEvent::Blur | InputEvent::PressEnter { .. }
                ) {
                    let raw = input.read(cx).value().to_string();
                    let trimmed = raw.trim();
                    let next_path = if trimmed.is_empty() {
                        None
                    } else {
                        Some(PathBuf::from(trimmed))
                    };
                    this.settings_store.set_loader_bin_file(next_path);
                    cx.notify();
                }
            });

        let loader_weak = cx.entity().downgrade();
        let loader_for_keys = loader_weak.clone();
        let main_window_handle = window.window_handle();
        let keystroke_interceptor = cx.intercept_keystrokes(move |_, event_window, cx| {
            if event_window.window_handle().window_id() != main_window_handle.window_id() {
                return;
            }
            let (blocked, dialog_window) = loader_for_keys
                .update(cx, |loader, _| {
                    (loader.dialog_modal_blocked(), loader.dialog_window)
                })
                .unwrap_or_default();
            if blocked {
                cx.stop_propagation();
                if let Some(dialog_window) = dialog_window {
                    let _ = dialog_window.update(cx, |_, window, _| window.activate_window());
                }
            }
        });

        let usb_backend = preferred_backend();

        #[cfg(not(test))]
        let poll_task = Some(cx.spawn_in(window, async move |this, cx| {
            // Perform an immediate scan, then poll every second while idle.
            loop {
                let backend_opt = this
                    .update(cx, |loader, _| {
                        loader.active_job.is_none().then_some(loader.usb_backend)
                    })
                    .ok()
                    .flatten();
                if let Some(backend) = backend_opt {
                    let scan_result =
                        cx.background_executor()
                            .spawn(async move {
                                UsbUtil::try_detect_attached_boards_with_backend(backend)
                            })
                            .await;
                    let alive = this
                        .update(cx, |loader, cx| {
                            if loader.active_job.is_none()
                                && loader.usb_backend == backend
                                && let Ok(map) = scan_result
                            {
                                let (boards, counts) = boards_from_map(map);
                                loader.apply_detected_boards(boards, counts, cx);
                            }
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        }));
        #[cfg(test)]
        let poll_task = None;

        let mut loader = Self {
            settings_store,
            bin_input,
            _bin_input_subscription: bin_input_subscription,
            cached_bitstream_probe: None,
            boards: Vec::new(),
            board_counts: HashMap::new(),
            selected_board: None,
            usb_backend,
            active_job: None,
            load_status: None,
            show_log: false,
            window_scroll: SmoothScrollHandle::default(),
            status_scroll: SmoothScrollHandle::default(),
            log_scroll: SmoothScrollHandle::default(),
            status_message: "Ready".to_owned(),
            browse_pending: false,
            dialog_window: None,
            dialog_window_pending: false,
            switching_window_mode: false,
            _keystroke_interceptor: keystroke_interceptor,
            _poll_task: poll_task,
            load_animation_task: None,
            loader_opened_tracked: false,
            #[cfg(test)]
            test_load_hook: None,
            #[cfg(test)]
            test_board_scan_hook: None,
        };
        loader.track_loader_opened(window);
        loader
    }

    fn track_loader_opened(&mut self, window: &Window) {
        if self.loader_opened_tracked {
            return;
        }
        if self.settings_store.settings().send_analytics != Some(true) {
            return;
        }
        self.loader_opened_tracked = true;
        let bounds = window.bounds();
        let props = alchitry_analytics::Props::new()
            .with("uiScale", self.settings_store.settings().ui_scale as f64)
            .with(
                "windowSize",
                format!(
                    "{}x{}",
                    f32::from(bounds.size.width).round() as i32,
                    f32::from(bounds.size.height).round() as i32
                ),
            );
        alchitry_analytics::track_event("alchitry_loader_opened", props);
    }

    pub(crate) fn dialog_modal_blocked(&self) -> bool {
        self.dialog_window.is_some() || self.dialog_window_pending
    }

    pub(crate) fn save_window_state(&mut self, window: &Window) {
        self.settings_store
            .set_loader_window_bounds(saved_window_bounds(window.window_bounds()));
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.save_window_state(window);
        if let Some(job) = &self.active_job {
            job.cancel();
        }
        true
    }

    pub(crate) fn apply_detected_boards(
        &mut self,
        boards: Vec<IndexedBoard>,
        counts: HashMap<Board, usize>,
        cx: &mut Context<Self>,
    ) {
        if self.boards == boards && self.board_counts == counts {
            return;
        }
        self.boards = boards;
        self.board_counts = counts;
        if !self
            .selected_board
            .is_some_and(|sel| self.boards.contains(&sel))
        {
            self.selected_board = self.boards.first().copied();
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_detected_boards_list(
        &mut self,
        boards: Vec<IndexedBoard>,
        cx: &mut Context<Self>,
    ) {
        let mut counts = HashMap::new();
        for entry in &boards {
            *counts.entry(entry.board).or_insert(0) += 1;
        }
        self.apply_detected_boards(boards, counts, cx);
    }

    pub(crate) fn scan_boards(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() {
            return;
        }
        let backend = self.usb_backend;
        #[cfg(test)]
        if let Some(hook) = self.test_board_scan_hook.clone() {
            match hook.borrow_mut()(backend) {
                Ok(boards) => {
                    let count = boards.len();
                    self.set_detected_boards_list(boards, cx);
                    self.status_message = if count == 0 {
                        "USB scan complete — no boards found.".to_owned()
                    } else if count == 1 {
                        "USB scan complete — 1 board found.".to_owned()
                    } else {
                        format!("USB scan complete — {count} boards found.")
                    };
                }
                Err(error) => {
                    self.status_message = format!("USB scan failed: {error}");
                }
            }
            cx.notify();
            return;
        }

        self.status_message = "Scanning USB…".to_owned();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { UsbUtil::try_detect_attached_boards_with_backend(backend) })
                .await;
            let _ = this.update(cx, |loader, cx| {
                if loader.usb_backend != backend {
                    return;
                }
                match result {
                    Ok(map) => {
                        let (boards, counts) = boards_from_map(map);
                        let count = boards.len();
                        loader.apply_detected_boards(boards, counts, cx);
                        loader.status_message = if count == 0 {
                            "USB scan complete — no boards found.".to_owned()
                        } else if count == 1 {
                            "USB scan complete — 1 board found.".to_owned()
                        } else {
                            format!("USB scan complete — {count} boards found.")
                        };
                    }
                    Err(error) => {
                        loader.status_message = format!("USB scan failed: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn set_usb_backend(&mut self, next: UsbBackend, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() || self.usb_backend == next {
            return;
        }
        let supported = match next {
            UsbBackend::D2xx => has_d2xx(),
            UsbBackend::LibUsb => has_libusb(),
        };
        if !supported {
            return;
        }
        self.usb_backend = next;
        self.status_message = format!("Switched USB backend to {}.", backend_label(next));
        self.scan_boards(window, cx);
        cx.notify();
    }

    pub(crate) fn select_bin_path(
        &mut self,
        path: PathBuf,
        record_recent: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let display = path.to_string_lossy().into_owned();
        self.bin_input.update(cx, |input, cx| {
            input.set_value(display, window, cx);
        });
        if record_recent {
            self.settings_store.record_loader_recent_file(path);
        } else {
            self.settings_store.set_loader_bin_file(Some(path));
        }
        cx.notify();
    }

    fn browse_bin_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browse_pending || self.active_job.is_some() {
            return;
        }
        self.browse_pending = true;
        let current = self.bin_input.read(cx).value().to_string();
        let starting_dir = Path::new(current.trim())
            .parent()
            .filter(|dir| dir.is_dir())
            .map(Path::to_path_buf)
            .or_else(|| {
                let ws = self.settings_store.default_workspace();
                ws.is_dir().then_some(ws)
            });

        cx.spawn_in(window, async move |this, cx| {
            let mut dialog = AsyncFileDialog::new()
                .set_title("Select a Bitstream (.bit / .bin) File")
                .add_filter("Bitstream (*.bit, *.bin)", &["bit", "bin"])
                .add_filter("Xilinx Bitstream (*.bit)", &["bit"])
                .add_filter("Raw Bitstream (*.bin)", &["bin"]);
            if let Some(dir) = starting_dir {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_file().await;
            let _ = this.update_in(cx, |loader, window, cx| {
                loader.browse_pending = false;
                if let Some(file) = picked {
                    loader.select_bin_path(file.path().to_path_buf(), true, window, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn start_load(
        &mut self,
        target: LoadTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_job.is_some() {
            return;
        }
        let Some(selected) = self.selected_board else {
            self.status_message = "No board detected.".to_owned();
            cx.notify();
            return;
        };
        if target == LoadTarget::Ram && selected.board.family() == FpgaFamily::Ice40 {
            self.status_message = format!(
                "Loading {} to RAM is not supported; use Program Flash instead.",
                selected.board.name()
            );
            cx.notify();
            return;
        }
        let bin_path = if target == LoadTarget::Erase {
            None
        } else {
            let raw = self.bin_input.read(cx).value().to_string();
            let (path, state) = probe_bitstream_path(&raw, &mut self.cached_bitstream_probe);
            let validation = validate_bitstream_for_board(&state, Some(selected.board));
            match (path, validation) {
                (Some(path), BitstreamValidation::Valid(_)) => {
                    self.settings_store.record_loader_recent_file(path.clone());
                    Some(path)
                }
                (_, validation) => {
                    self.status_message = validation
                        .error_message()
                        .unwrap_or_else(|| "Select a valid .bit or .bin file first.".to_owned());
                    cx.notify();
                    return;
                }
            }
        };

        self.show_log = false;
        self.load_status = Some(LoadUiState::new_starting(Some(selected.board), target));
        self.status_message = match target {
            LoadTarget::Flash => format!("Programming flash on {}…", selected.board.name()),
            LoadTarget::Ram => format!("Loading RAM on {}…", selected.board.name()),
            LoadTarget::Erase => format!("Erasing flash on {}…", selected.board.name()),
        };

        let event_name = match target {
            LoadTarget::Flash => "load_flash",
            LoadTarget::Ram => "load_ram",
            LoadTarget::Erase => "erase_board",
        };
        alchitry_analytics::track_event(
            event_name,
            alchitry_analytics::Props::new()
                .with("board", selected.board.name())
                .with("source", "loader"),
        );
        alchitry_analytics::add_breadcrumb(
            "board",
            format!("{event_name} ({}) [loader]", selected.board.name()),
        );

        let backend = self.usb_backend;
        #[cfg(test)]
        let job = if let Some(hook) = self.test_load_hook.clone() {
            hook.borrow_mut()(selected.board, selected.index, bin_path, target, backend)
        } else {
            JobHandle::load_bin(
                selected.board,
                selected.index,
                bin_path,
                target,
                Some(backend),
            )
        };
        #[cfg(not(test))]
        let job = JobHandle::load_bin(
            selected.board,
            selected.index,
            bin_path,
            target,
            Some(backend),
        );

        let id = job.control.id;
        self.active_job = Some(job.control);
        let events = job.events;
        cx.spawn_in(window, async move |loader, cx| {
            while let Ok(event) = events.recv().await {
                let finished = matches!(
                    event,
                    JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled
                );
                let _ = loader.update(cx, |loader, cx| {
                    loader.handle_job_event(id, event, cx);
                });
                if finished {
                    break;
                }
            }
        })
        .detach();

        #[cfg(not(test))]
        {
            self.load_animation_task = Some(cx.spawn_in(window, async move |loader, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(40))
                        .await;
                    let keep_going = loader
                        .update(cx, |loader, cx| {
                            let Some(load) = loader.load_status.as_mut() else {
                                return false;
                            };
                            if !load.is_running() {
                                return false;
                            }
                            load.advance_animation(0.035);
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep_going {
                        break;
                    }
                }
            }));
        }

        cx.notify();
    }

    pub(crate) fn cancel_job(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = &self.active_job {
            job.cancel();
            self.status_message = "Cancelling…".to_owned();
            cx.notify();
        }
    }

    fn handle_job_event(&mut self, id: u64, event: JobEvent, cx: &mut Context<Self>) {
        if !self.active_job.as_ref().is_some_and(|job| job.id == id) {
            return;
        }
        match event {
            JobEvent::Load(load_event) => {
                if let Some(state) = self.load_status.as_mut() {
                    state.apply_event(load_event);
                    self.status_message = match &state.outcome {
                        LoadOutcome::Running => {
                            if let Some((_, stage)) = state.active_stage() {
                                if let Some((current, total)) = stage.progress {
                                    let pct =
                                        ((current as u128 * 100) / total.max(1) as u128).min(100);
                                    format!("{}… {pct}%", stage.label)
                                } else {
                                    format!("{}…", stage.label)
                                }
                            } else {
                                state.header_title()
                            }
                        }
                        LoadOutcome::Succeeded { message } => {
                            format!("{message} ({})", format_duration(state.elapsed()))
                        }
                        LoadOutcome::Failed { summary, .. } => summary.clone(),
                        LoadOutcome::Cancelled => "Load cancelled.".to_owned(),
                    };
                }
            }
            JobEvent::Finished { .. } | JobEvent::Failed(_) | JobEvent::Cancelled => {
                self.active_job = None;
                self.load_animation_task = None;
            }
            JobEvent::Output(_)
            | JobEvent::Status(_)
            | JobEvent::TestReport(_)
            | JobEvent::BuildReport { .. } => {}
        }
        cx.notify();
    }

    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog_loader = cx.entity().downgrade();
        let main_window = window.window_handle();
        let settings = self.settings_store.settings().clone();
        self.open_dialog(
            AlchitryDialogOptions::new("Settings")
                .default_size(size(px(1000.), px(750.)))
                .min_size(size(px(480.), px(360.))),
            window,
            cx,
            move |window, cx| {
                SettingsWindow::new_for_loader(dialog_loader, main_window, settings, window, cx)
            },
        );
    }

    fn open_dialog<V: Render + 'static>(
        &mut self,
        options: AlchitryDialogOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
        build_content: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
    ) {
        if let Some(dialog_window) = self.dialog_window {
            if dialog_window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.dialog_window = None;
        }
        if self.dialog_window_pending {
            return;
        }

        self.dialog_window_pending = true;
        cx.notify();
        let error_message = format!("Could not open {}", options.title.to_lowercase());
        let loader_entity = cx.entity().downgrade();
        let main_window = window.window_handle();
        cx.spawn_in(window, async move |this, cx| {
            let open_task = this.update_in(cx, |_, parent_window, cx| {
                open_alchitry_dialog(
                    options,
                    parent_window,
                    cx,
                    build_content,
                    move |handle, cx| {
                        let is_current = loader_entity
                            .update(cx, |loader, cx| {
                                let is_current =
                                    loader.dialog_window.is_some_and(|dialog_window| {
                                        dialog_window.window_id() == handle.window_id()
                                    });
                                if is_current {
                                    loader.dialog_window = None;
                                    loader.dialog_window_pending = false;
                                }
                                cx.notify();
                                is_current
                            })
                            .unwrap_or(false);
                        if is_current {
                            let _ = main_window.update(cx, |_, window, _| window.activate_window());
                        }
                    },
                )
            });
            let result = match open_task {
                Ok(open_task) => open_task.await,
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |loader, window, cx| {
                loader.dialog_window_pending = false;
                match result {
                    Ok((handle, _)) => {
                        loader.dialog_window = Some(handle);
                        window.blur(cx);
                    }
                    Err(error) => {
                        loader.status_message = format!("{error_message}: {error}");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn apply_settings(
        &mut self,
        updated: ToolSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let keymap = updated.keymap;
        let shortcuts = updated.shortcuts.clone();
        self.settings_store.update(updated)?;
        alchitry_analytics::set_analytics_enabled(
            self.settings_store
                .settings()
                .send_analytics
                .unwrap_or(false),
        );
        alchitry_analytics::set_crash_reporting_enabled(
            self.settings_store
                .settings()
                .send_crash_reports
                .unwrap_or(false),
        );
        self.track_loader_opened(window);
        apply_keybindings(keymap, &shortcuts, cx);
        LabsTheme::from_settings(self.settings_store.settings()).apply(cx);
        cx.refresh_windows();
        self.status_message = "Saved settings.".to_owned();
        cx.notify();
        Ok(())
    }

    pub(crate) fn switch_to_labs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_job.is_some() || self.switching_window_mode {
            return;
        }
        self.switching_window_mode = true;
        self.save_window_state(window);
        let previous_mode = self.settings_store.settings().window_mode;
        self.settings_store.set_window_mode(AppWindowMode::Labs);
        let settings = self.settings_store.settings().clone();
        crate::windows::warm_component_catalog();
        std::thread::Builder::new()
            .name("alchitry-primitive-sv-warm".to_owned())
            .spawn(alchitry_project::warm_primitive_sv_cache)
            .ok();
        let open_task = open_labs_window(&settings, cx);
        let current_window = window.window_handle();
        cx.spawn(async move |this, cx| match open_task.await {
            Ok((labs_window, _)) => {
                let _ = this.update(cx, |loader, cx| {
                    if let Some(dialog_window) = loader.dialog_window.take() {
                        let _ = dialog_window.update(cx, |_, dialog, _| dialog.remove_window());
                    }
                });
                let _ = current_window.update(cx, |_, window, _| window.remove_window());
                let _ = labs_window.update(cx, |_, window, _| window.activate_window());
            }
            Err(error) => {
                let _ = this.update(cx, |loader, cx| {
                    loader.switching_window_mode = false;
                    loader.settings_store.set_window_mode(previous_mode);
                    loader.status_message = format!("Could not open Alchitry Labs: {error}");
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_light_theme = !cx.theme().is_dark();
        let divider_color = cx.theme().title_bar_border;
        let dark_title_bar: Hsla = rgb(LabsTheme::dark().title_bar).into();
        let busy = self.active_job.is_some();

        TitleBar::new()
            .h_10()
            .border_b_0()
            .pl_0()
            .bg(cx.theme().title_bar)
            .window_controls(false)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .h_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_1()
                            .h_full()
                            .child({
                                #[cfg(target_os = "macos")]
                                let width = px(80.);
                                #[cfg(not(target_os = "macos"))]
                                let width = px(12.);
                                div().w(width).flex_shrink_0()
                            })
                            .child(
                                div()
                                    .id("alchitry-logo")
                                    .h_full()
                                    .aspect_square()
                                    .flex_shrink_0()
                                    .test_support()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(if is_light_theme {
                                        div()
                                            .id("alchitry-logo-badge")
                                            .test_support()
                                            .size(relative(0.88))
                                            .rounded_full()
                                            .bg(dark_title_bar)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(svg_image(LOGO_SVG.clone()).size(relative(0.9)))
                                            .into_any_element()
                                    } else {
                                        svg_image(LOGO_SVG.clone())
                                            .size(relative(0.8))
                                            .into_any_element()
                                    }),
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "loader-switch-to-labs",
                                    Icon::default().path("alchitry/icons/swap_horiz.svg"),
                                    "Switch to Alchitry Labs",
                                )
                                .disabled(busy)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.switch_to_labs(window, cx);
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .w(px(1.))
                                    .h(px(20.))
                                    .mx(px(4.))
                                    .flex_shrink_0()
                                    .bg(divider_color),
                            )
                            .child(
                                toolbar_action_button(
                                    cx,
                                    "loader-open-settings",
                                    Icon::default().path("alchitry/icons/settings.svg"),
                                    "Settings…",
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_settings(window, cx);
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .id("titlebar-title")
                            .test_support()
                            .flex_shrink_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .px_2()
                            .text_base()
                            .child(app_window_title("Alchitry Loader")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .flex_1()
                            .h_full()
                            .child(
                                toolbar_icon_button(
                                    cx,
                                    "minimize-window",
                                    "alchitry/icons/minimize.svg",
                                    "Minimize",
                                )
                                .on_click(|_, window, _| window.minimize_window()),
                            )
                            .child(titlebar_close_button(cx, "close-window").on_click(
                                cx.listener(|this, _, window, cx| {
                                    if this.request_close(window, cx) {
                                        window.remove_window();
                                    }
                                }),
                            )),
                    ),
            )
    }

    fn render_board_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let busy = self.active_job.is_some();
        let boards = self.boards.clone();
        let counts = self.board_counts.clone();
        let selected = self.selected_board;
        let view = cx.entity();

        let selector = if boards.is_empty() {
            Button::new("loader-board-selector")
                .flex_1()
                .outline()
                .label("No boards detected — Click to scan")
                .tooltip("Scan USB for connected Alchitry boards")
                .disabled(busy)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.scan_boards(window, cx);
                }))
                .into_any_element()
        } else {
            let selector_label = selected
                .map(|entry| entry.display_label(&counts))
                .unwrap_or_else(|| "Select a board".to_owned());
            Button::new("loader-board-selector")
                .flex_1()
                .outline()
                .label(selector_label)
                .disabled(busy)
                .dropdown_menu(move |menu, window, _cx| {
                    let view_for_items = view.clone();
                    let counts_for_items = counts.clone();
                    let menu = boards.iter().copied().fold(menu, |menu, entry| {
                        let label = entry.display_label(&counts_for_items);
                        menu.item(
                            PopupMenuItem::new(label)
                                .checked(selected == Some(entry))
                                .on_click(window.listener_for(
                                    &view_for_items,
                                    move |loader, _, _, cx| {
                                        loader.selected_board = Some(entry);
                                        cx.notify();
                                    },
                                )),
                        )
                    });
                    let view_for_refresh = view.clone();
                    menu.separator()
                        .item(
                            PopupMenuItem::new("Rescan USB").on_click(window.listener_for(
                                &view_for_refresh,
                                |loader, _, window, cx| {
                                    loader.scan_boards(window, cx);
                                },
                            )),
                        )
                })
                .into_any_element()
        };

        card(cx)
            .id("loader-board-card")
            .test_support()
            .flex_none()
            .flex_row()
            .items_center()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .font_semibold()
                    .text_color(theme.muted_foreground)
                    .child("BOARD"),
            )
            .child(selector)
    }

    fn render_bin_card(
        &self,
        validation: &BitstreamValidation,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let busy = self.active_job.is_some();
        let accent = theme.primary;
        let drop_bg = theme.drop_target;

        let (meta_text, meta_tooltip, meta_color, has_error) = match validation {
            BitstreamValidation::Empty => (
                "No file selected".to_owned(),
                None,
                theme.muted_foreground,
                false,
            ),
            BitstreamValidation::WrongExtension => (
                "Expected a .bit or .bin file".to_owned(),
                None,
                theme.danger,
                true,
            ),
            BitstreamValidation::NotFound => {
                ("File not found".to_owned(), None, theme.danger, true)
            }
            BitstreamValidation::Invalid(msg)
            | BitstreamValidation::UnsupportedOnBoard(msg)
            | BitstreamValidation::PartMismatch(msg) => {
                (msg.clone(), Some(msg.clone()), theme.danger, true)
            }
            BitstreamValidation::Valid(BitstreamFormat::Bin { bytes }) => (
                format!("{} · Valid .bin", format_bytes(*bytes)),
                None,
                theme.muted_foreground,
                false,
            ),
            BitstreamValidation::Valid(BitstreamFormat::Bit {
                payload_bytes,
                header,
            }) => {
                let label = match header.part_name.as_deref() {
                    Some(part) => format!("{} · Valid .bit ({part})", format_bytes(*payload_bytes)),
                    None => format!("{} · Valid .bit", format_bytes(*payload_bytes)),
                };
                (label, header.summary(), theme.muted_foreground, false)
            }
        };

        let recent_files = self.settings_store.settings().loader_recent_files.clone();
        let current_trimmed = self.bin_input.read(cx).value().trim().to_owned();

        let mut input = Input::new(&self.bin_input)
            .id("loader-bin-input")
            .disabled(busy);
        if has_error {
            input = input.focus_bordered(false).border_color(theme.danger);
        }

        let recent_row = if recent_files.is_empty() {
            div()
                .h(rems(1.6))
                .flex()
                .items_center()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child("Drop a .bit or .bin file here or browse to select one")
                .into_any_element()
        } else {
            let mut row = div()
                .id("loader-recent-files")
                .test_support()
                .min_h(rems(1.6))
                .flex()
                .items_center()
                .gap_1p5()
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Recent:"),
                );
            for (index, path) in recent_files.iter().enumerate() {
                let chip_label = recent_chip_label(path, &recent_files);
                let tooltip_path = path.display().to_string();
                let is_current = current_trimmed == tooltip_path;
                let click_path = path.clone();
                let hover_bg = theme.muted;
                row = row.child(
                    div()
                        .id(("loader-recent-chip", index))
                        .test_support()
                        .aria_label(chip_label.clone())
                        .flex_shrink_1()
                        .min_w_0()
                        .max_w(px(160.))
                        .px_2()
                        .py_0p5()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(if is_current {
                            theme.primary
                        } else {
                            theme.border
                        })
                        .bg(if is_current {
                            theme.primary.alpha(0.14)
                        } else {
                            theme.muted
                        })
                        .text_xs()
                        .text_color(theme.foreground)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .when(!busy, |el| {
                            el.cursor_pointer()
                                .hover(move |el| el.bg(hover_bg.mix(theme.foreground, 0.06)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_bin_path(click_path.clone(), false, window, cx);
                                }))
                        })
                        .tooltip(move |window, cx| {
                            Tooltip::new(tooltip_path.clone()).build(window, cx)
                        })
                        .child(chip_label),
                );
            }
            row.into_any_element()
        };

        card(cx)
            .id("loader-bin-card")
            .test_support()
            .flex_none()
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_color(accent).bg(drop_bg)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                if this.active_job.is_some() {
                    return;
                }
                if let Some(first) = paths.paths().first() {
                    let is_valid = matches!(
                        probe_bitstream_path(
                            &first.to_string_lossy(),
                            &mut this.cached_bitstream_probe
                        )
                        .1,
                        BitstreamFileState::Valid(_)
                    );
                    this.select_bin_path(first.clone(), is_valid, window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_semibold()
                            .text_color(theme.muted_foreground)
                            .child("BITSTREAM FILE"),
                    )
                    .child(
                        div()
                            .id("loader-bin-meta")
                            .test_support()
                            .aria_label(meta_text.clone())
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_xs()
                            .text_color(meta_color)
                            .when_some(meta_tooltip, |el, tip| {
                                el.tooltip(move |window, cx| {
                                    Tooltip::new(tip.clone()).build(window, cx)
                                })
                            })
                            .child(meta_text),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(input))
                    .child(
                        Button::new("loader-browse-bin")
                            .outline()
                            .label("Browse…")
                            .disabled(busy || self.browse_pending)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.browse_bin_file(window, cx);
                            })),
                    ),
            )
            .child(recent_row)
    }

    fn render_action_row(&self, bin_valid: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.active_job.is_some();
        let has_board = self.selected_board.is_some();
        let supports_ram = self
            .selected_board
            .is_some_and(|entry| entry.board.family() != FpgaFamily::Ice40);
        let is_ice40 = self
            .selected_board
            .is_some_and(|entry| entry.board.family() == FpgaFamily::Ice40);
        let can_cancel = self
            .load_status
            .as_ref()
            .is_some_and(LoadUiState::can_cancel);

        div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                Button::new("loader-erase-flash")
                    .outline()
                    .icon(Icon::default().path("alchitry/icons/erase.svg"))
                    .label("Erase Flash")
                    .disabled(!has_board || busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.start_load(LoadTarget::Erase, window, cx);
                    })),
            )
            .child(if busy {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("loader-cancel")
                            .danger()
                            .icon(Icon::default().path("alchitry/icons/cancel.svg"))
                            .label("Cancel")
                            .disabled(!can_cancel)
                            .tooltip(if can_cancel {
                                "Cancel board load"
                            } else {
                                "Cannot cancel once programming has started"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cancel_job(cx);
                            })),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("loader-program-ram")
                            .outline()
                            .icon(Icon::default().path("alchitry/icons/load_temp.svg"))
                            .label("Program RAM")
                            .disabled(!has_board || !bin_valid || !supports_ram)
                            .tooltip(if is_ice40 {
                                "Program RAM is not supported on iCE40 boards (Cu / Cu V2)"
                            } else {
                                "Load temporary bitstream into FPGA RAM"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_load(LoadTarget::Ram, window, cx);
                            })),
                    )
                    .child(
                        Button::new("loader-program-flash")
                            .primary()
                            .icon(Icon::default().path("alchitry/icons/load.svg"))
                            .label("Program Flash")
                            .disabled(!has_board || !bin_valid)
                            .tooltip("Write persistent bitstream to onboard flash")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_load(LoadTarget::Flash, window, cx);
                            })),
                    )
                    .into_any_element()
            })
    }

    fn render_progress_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let mono_font = theme.mono_font_family.clone();

        let (accent, title, meta_text, elapsed_text, has_logs) = match &self.load_status {
            Some(load) => {
                let accent = match &load.outcome {
                    LoadOutcome::Running => theme.progress_bar,
                    LoadOutcome::Succeeded { .. } if !load.warnings.is_empty() => theme.warning,
                    LoadOutcome::Succeeded { .. } => theme.success,
                    LoadOutcome::Failed { .. } => theme.danger,
                    LoadOutcome::Cancelled => theme.warning,
                };
                let mut parts = Vec::new();
                if let Some(board) = load.board {
                    parts.push(board.name().to_owned());
                }
                if let Some(name) = &load.file_name {
                    parts.push(name.clone());
                }
                let elapsed =
                    if load.is_running() || matches!(load.outcome, LoadOutcome::Succeeded { .. }) {
                        Some(format_duration(load.elapsed()))
                    } else {
                        None
                    };
                (
                    accent,
                    load.header_title(),
                    parts.join(" · "),
                    elapsed,
                    !load.log_lines.is_empty(),
                )
            }
            None => {
                let meta = self
                    .selected_board
                    .map(|b| b.board.name().to_owned())
                    .unwrap_or_default();
                (
                    theme.muted_foreground,
                    "Ready to program".to_owned(),
                    meta,
                    None,
                    false,
                )
            }
        };

        let progress_bar = {
            let track = div()
                .flex_none()
                .w_full()
                .h(px(6.))
                .rounded_full()
                .bg(theme.muted)
                .overflow_hidden()
                .relative();
            match &self.load_status {
                Some(load) => match &load.outcome {
                    LoadOutcome::Running => {
                        let active_progress = load.active_stage().and_then(|(_, s)| s.progress);
                        if let Some((current, total)) = active_progress {
                            let frac = (current as f32 / total.max(1) as f32).clamp(0.0, 1.0);
                            track.child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .bg(theme.progress_bar)
                                    .rounded_full(),
                            )
                        } else {
                            let offset = (load.animation_phase * 1.35) - 0.35;
                            track.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(relative(offset))
                                    .w(relative(0.35))
                                    .bg(theme.progress_bar)
                                    .rounded_full(),
                            )
                        }
                    }
                    LoadOutcome::Succeeded { .. } => {
                        track.child(div().h_full().w_full().bg(accent).rounded_full())
                    }
                    LoadOutcome::Failed { .. } | LoadOutcome::Cancelled => {
                        let done_count = load
                            .stages
                            .iter()
                            .filter(|s| s.status == StageStatus::Done)
                            .count();
                        let frac = if load.stages.is_empty() {
                            0.15
                        } else {
                            ((done_count as f32 + 0.5) / load.stages.len() as f32).clamp(0.1, 1.0)
                        };
                        track.child(div().h_full().w(relative(frac)).bg(accent).rounded_full())
                    }
                },
                None => track,
            }
        };

        let body_content = if self.show_log
            && let Some(load) = &self.load_status
            && !load.log_lines.is_empty()
        {
            let log_text = load.log_lines.join("\n");
            smooth_vertical_scroll_region(
                "loader-log-region",
                "loader-log-scroll",
                &self.log_scroll,
                div()
                    .w_full()
                    .p_2()
                    .font_family(mono_font)
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(log_text),
            )
            .size_full()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.title_bar)
            .into_any_element()
        } else if let Some(load) = &self.load_status
            && load.is_preflight_failure()
        {
            let (summary, detail) = match &load.outcome {
                LoadOutcome::Failed {
                    summary, detail, ..
                } => (summary.clone(), detail.clone()),
                _ => (String::new(), None),
            };
            smooth_vertical_scroll_region(
                "loader-status-region",
                "loader-status-scroll",
                &self.status_scroll,
                div().w_full().flex().flex_col().gap_2().pr_2().child(
                    div()
                        .id("loader-error-banner")
                        .test_support()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2p5()
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.danger.alpha(0.55))
                        .bg(theme.danger.alpha(0.1))
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(theme.danger)
                                .child(summary),
                        )
                        .when_some(detail, |el, detail| {
                            el.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(detail),
                            )
                        }),
                ),
            )
            .size_full()
            .into_any_element()
        } else {
            let preview_stages: Vec<LoadStageEntry>;
            let stages: &[LoadStageEntry] = match &self.load_status {
                Some(load) => &load.stages,
                None => {
                    preview_stages = initial_stages(
                        self.selected_board.map(|entry| entry.board),
                        LoadTarget::Flash,
                    );
                    &preview_stages
                }
            };

            let stage_rows = stages.iter().enumerate().map(|(index, stage)| {
                let (dot_color, text_color, semibold) = match stage.status {
                    StageStatus::Done => (theme.success, theme.muted_foreground, false),
                    StageStatus::Active => (theme.progress_bar, theme.foreground, true),
                    StageStatus::Failed => (theme.danger, theme.danger, true),
                    StageStatus::Pending => {
                        (theme.border, theme.muted_foreground.alpha(0.7), false)
                    }
                };
                let right_text = match stage.status {
                    StageStatus::Done => {
                        if stage.kind == LoadStageKind::ReadingFlashId {
                            stage.meta.clone().unwrap_or_else(|| "Done".to_owned())
                        } else {
                            "Done".to_owned()
                        }
                    }
                    StageStatus::Failed => "Failed".to_owned(),
                    StageStatus::Active => {
                        if let Some((current, total)) = stage.progress {
                            let pct = ((current as u128 * 100) / total.max(1) as u128).min(100);
                            if total >= 1024 {
                                format!(
                                    "{} / {} ({pct}%)",
                                    format_bytes(current),
                                    format_bytes(total)
                                )
                            } else {
                                format!("{pct}%")
                            }
                        } else {
                            stage.meta.clone().unwrap_or_else(|| "Working…".to_owned())
                        }
                    }
                    StageStatus::Pending => stage.meta.clone().unwrap_or_default(),
                };
                let row_aria = if right_text.is_empty() {
                    stage.label.clone()
                } else {
                    format!("{}: {right_text}", stage.label)
                };
                div()
                    .id(("loader-stage-row", index))
                    .test_support()
                    .aria_label(row_aria)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(div().size(px(7.)).rounded_full().bg(dot_color).flex_none())
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_color(text_color)
                                    .when(semibold, |el| el.font_semibold())
                                    .child(stage.label.clone()),
                            ),
                    )
                    .when(!right_text.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .text_color(if stage.status == StageStatus::Failed {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(right_text),
                        )
                    })
            });

            let failure_banner = self
                .load_status
                .as_ref()
                .and_then(|load| match &load.outcome {
                    LoadOutcome::Failed {
                        summary, detail, ..
                    } => Some((summary.clone(), detail.clone())),
                    _ => None,
                });

            smooth_vertical_scroll_region(
                "loader-status-region",
                "loader-status-scroll",
                &self.status_scroll,
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pr_2()
                    .children(stage_rows)
                    .when_some(failure_banner, |container, (summary, detail)| {
                        container.child(
                            div()
                                .id("loader-error-banner")
                                .test_support()
                                .mt_2()
                                .p_2()
                                .rounded(theme.radius)
                                .border_1()
                                .border_color(theme.danger.alpha(0.55))
                                .bg(theme.danger.alpha(0.1))
                                .text_xs()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(theme.danger)
                                        .child(summary),
                                )
                                .when_some(detail.filter(|d| !d.is_empty()), |el, detail| {
                                    el.child(div().text_color(theme.muted_foreground).child(detail))
                                }),
                        )
                    }),
            )
            .size_full()
            .into_any_element()
        };

        div()
            .id("loader-progress-panel")
            .test_support()
            .flex_1()
            .min_h(px(230.))
            .flex()
            .flex_col()
            .border_1()
            .border_color(theme.border)
            .rounded(theme.radius)
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(theme.muted)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().size(px(8.)).rounded_full().bg(accent).flex_none())
                            .child(
                                div()
                                    .id("loader-progress-title")
                                    .test_support()
                                    .aria_label(title.clone())
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(theme.foreground)
                                    .whitespace_nowrap()
                                    .child(title),
                            )
                            .when(!meta_text.is_empty(), |row| {
                                row.child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(meta_text),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when_some(elapsed_text, |row, elapsed| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(elapsed),
                                )
                            })
                            .when(has_logs, |row| {
                                let view = cx.weak_entity();
                                row.child(multi_slider_compact(
                                    "loader-view-slider",
                                    vec![
                                        MultiSliderOption::new(
                                            false,
                                            "Stages",
                                            "loader-view-stages",
                                        ),
                                        MultiSliderOption::new(true, "Log", "loader-view-log"),
                                    ],
                                    self.show_log,
                                    window,
                                    cx,
                                    move |show_log, _window, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            if this.show_log != show_log {
                                                this.show_log = show_log;
                                                cx.notify();
                                            }
                                        });
                                    },
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .p_3()
                    .child(progress_bar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .relative()
                            .child(div().absolute().inset_0().child(body_content)),
                    ),
            )
    }

    fn render_status_bar(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let busy = self.active_job.is_some();
        let can_switch_backend = has_d2xx() && has_libusb();
        let status_text = self.status_message.replace(['\n', '\r'], " ");
        let view = cx.weak_entity();
        let backend_slider = MultiSlider::new(
            "loader-usb-backend",
            vec![
                MultiSliderOption::new(UsbBackend::D2xx, "D2XX", "loader-usb-backend-d2xx")
                    .tooltip(if can_switch_backend {
                        "Use FTDI D2XX USB backend"
                    } else {
                        "Active USB backend"
                    }),
                MultiSliderOption::new(UsbBackend::LibUsb, "libusb", "loader-usb-backend-libusb")
                    .tooltip(if can_switch_backend {
                        "Use libusb USB backend"
                    } else {
                        "Active USB backend"
                    }),
            ],
            self.usb_backend,
            move |backend, window, cx| {
                let _ = view.update(cx, |this, cx| this.set_usb_backend(backend, window, cx));
            },
        )
        .compact()
        .disabled(busy || !can_switch_backend)
        .render(window, cx);

        div()
            .id("loader-status-bar")
            .test_support()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .h(rems(2.25))
            .px_3()
            .border_t_1()
            .border_color(theme.status_bar_border)
            .bg(theme.status_bar)
            .text_xs()
            .child(
                div()
                    .id("loader-status-message")
                    .test_support()
                    .aria_label(status_text.clone())
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_color(theme.muted_foreground)
                    .child(status_text),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("USB:"),
                    )
                    .child(backend_slider),
            )
    }
}

impl Render for LoaderWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let raw_bin = self.bin_input.read(cx).value().to_string();
        let (_, file_state) = probe_bitstream_path(&raw_bin, &mut self.cached_bitstream_probe);
        let validation =
            validate_bitstream_for_board(&file_state, self.selected_board.map(|b| b.board));
        let bin_valid = validation.is_valid();

        let (top, right, bottom, left) = match window.window_decorations() {
            Decorations::Client { tiling } => (
                if tiling.top { px(0.) } else { px(-1.) },
                if tiling.right { px(0.) } else { px(-1.) },
                if tiling.bottom { px(0.) } else { px(-1.) },
                if tiling.left { px(0.) } else { px(-1.) },
            ),
            _ => (px(0.), px(0.), px(0.), px(0.)),
        };
        let radii = gpui_kit::component::window_corner_radii(window, cx);
        let dialog_modal_blocked = self.dialog_modal_blocked();
        let progress_panel = self.render_progress_panel(window, cx);
        let status_bar = self.render_status_bar(window, cx);

        div()
            .id("alchitry-loader-root")
            .test_support()
            .absolute()
            .top(top)
            .right(right)
            .bottom(bottom)
            .left(left)
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .child(self.render_titlebar(cx))
            .child(
                smooth_vertical_scroll_region(
                    "loader-window-scroll-region",
                    "loader-window-scroll",
                    &self.window_scroll,
                    div()
                        .w_full()
                        .min_h_full()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .p_4()
                        .child(self.render_board_card(cx))
                        .child(self.render_bin_card(&validation, cx))
                        .child(self.render_action_row(bin_valid, cx))
                        .child(progress_panel),
                )
                .flex_1()
                .min_h_0()
                .w_full(),
            )
            .child(status_bar)
            .when(dialog_modal_blocked, |this| {
                this.child(modal_backdrop(
                    radii,
                    cx,
                    cx.listener(|this, _, _, cx| {
                        if let Some(dialog_window) = this.dialog_window {
                            let _ =
                                dialog_window.update(cx, |_, window, _| window.activate_window());
                        }
                    }),
                ))
            })
    }
}

pub(crate) fn loader_window_options(saved: Option<&SavedWindowBounds>, cx: &App) -> WindowOptions {
    let mut window_options = TitleBar::window_options();
    window_options.window_min_size = Some(Size::new(px(LOADER_MIN_WIDTH), px(LOADER_MIN_HEIGHT)));
    if let Some(saved) = saved {
        let bounds = Bounds::new(
            point(px(saved.x), px(saved.y)),
            Size::new(px(saved.width), px(saved.height)),
        );
        let visible = cx.displays().iter().any(|display| {
            let intersection = bounds.intersect(&display.bounds());
            intersection.size.width > px(0.) && intersection.size.height > px(0.)
        });
        if saved.width >= LOADER_MIN_WIDTH && saved.height >= LOADER_MIN_HEIGHT && visible {
            window_options.window_bounds = Some(match saved.mode {
                SavedWindowMode::Windowed => WindowBounds::Windowed(bounds),
                SavedWindowMode::Maximized => WindowBounds::Maximized(bounds),
                SavedWindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
            });
            return window_options;
        }
    }
    window_options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
        None,
        size(px(LOADER_DEFAULT_WIDTH), px(LOADER_DEFAULT_HEIGHT)),
        cx,
    )));
    window_options
}

pub(crate) fn open_loader_window(
    saved_settings: &ToolSettings,
    initial_bin: Option<PathBuf>,
    cx: &mut App,
) -> Task<anyhow::Result<(AnyWindowHandle, Entity<LoaderWindow>)>> {
    let options = loader_window_options(saved_settings.loader_window.as_ref(), cx);
    open_window(options, cx, |window, cx| {
        let loader = cx.new(|cx| LoaderWindow::new(initial_bin, window, cx));
        let weak_loader = loader.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            weak_loader
                .update(cx, |loader, cx| loader.request_close(window, cx))
                .unwrap_or(true)
        });
        loader
    })
}
