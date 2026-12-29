//! Central board connections manager.
//!
//! Owns a single background USB scanner that polls for connected Alchitry boards
//! every 250 ms (1/4 second) off the UI thread and distributes immutable
//! [`BoardSnapshot`] updates to all GUI windows, panels, and background hardware
//! workers. All places that query or open board connections go through this
//! manager rather than calling `UsbUtil` directly.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Condvar, Mutex, RwLock},
    thread,
    time::{Duration, Instant},
};

use alchitry_boards::{BOARD_DISPLAY_ORDER, Board};
use alchitry_interface::{
    Ftdi, InterfaceError, SerialDevice, UsbBackend, UsbUtil, preferred_backend,
};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, Task};

/// Interval between automatic USB board detection scans (1/4 second).
#[cfg_attr(test, allow(dead_code))]
pub(crate) const BOARD_SCAN_INTERVAL: Duration = Duration::from_millis(250);

/// Default timeout when waiting for a requested fresh scan to complete.
const FRESH_SCAN_TIMEOUT: Duration = Duration::from_millis(600);

/// Grace period when acquiring a channel lease so a just-disconnected worker
/// finishing its final sleep/USB call can cleanly release before failing.
const CHANNEL_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(250);

/// Timeout for bitstream load / erase operations waiting for a paused JTAG
/// worker (e.g. Hardware Debugger) to release its channel lease.
const LOAD_CHANNEL_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Logical FTDI/USB channel on an Alchitry FT2232H board.
///
/// Interface A ([`UsbChannel::Jtag`]) and Interface B ([`UsbChannel::Serial`])
/// are independent hardware channels and may be held simultaneously on the same
/// board (for example, Hardware Debugger over JTAG alongside Serial Terminal or
/// Register Interface over UART).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum UsbChannel {
    Jtag,
    Serial,
}

impl UsbChannel {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Jtag => "JTAG",
            Self::Serial => "serial",
        }
    }
}

/// A single attached Alchitry board instance identified by board model and
/// zero-based device index within that board type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ConnectedBoard {
    pub(crate) board: Board,
    pub(crate) index: usize,
}

impl ConnectedBoard {
    pub(crate) const fn new(board: Board, index: usize) -> Self {
        Self { board, index }
    }

    pub(crate) const fn as_tuple(self) -> (Board, usize) {
        (self.board, self.index)
    }

    /// Formats the label for panel selectors (`"Alchitry Au · 1"`).
    pub(crate) fn panel_label(self) -> String {
        format!("{} · {}", self.board.name(), self.index + 1)
    }

    /// Formats the label for the standalone Loader window (`"Alchitry Au"` when
    /// unique, `"Alchitry Au [0]"` when multiple of the same model are attached).
    pub(crate) fn display_label(self, counts: &HashMap<Board, usize>) -> String {
        if counts.get(&self.board).copied().unwrap_or(0) > 1 {
            format!("{} [{}]", self.board.name(), self.index)
        } else {
            self.board.name().to_owned()
        }
    }
}

/// Immutable snapshot of currently attached Alchitry boards from the central
/// scanner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BoardSnapshot {
    /// Recognized attached boards in canonical [`BOARD_DISPLAY_ORDER`], then index.
    pub(crate) boards: Vec<ConnectedBoard>,
    /// Number of attached boards per recognized [`Board`] model.
    pub(crate) counts: HashMap<Board, usize>,
    /// Number of unrecognized FTDI devices detected.
    pub(crate) unknown_count: usize,
    /// Active USB backend used by the manager.
    pub(crate) backend: UsbBackend,
    /// Whether at least one scan (or test state injection) has completed.
    pub(crate) scanned: bool,
    /// Error message if the most recent scan failed.
    pub(crate) last_error: Option<String>,
    /// Monotonically increasing revision incremented on every completed update.
    pub(crate) revision: u64,
}

impl BoardSnapshot {
    pub(crate) fn empty(backend: UsbBackend) -> Self {
        Self {
            boards: Vec::new(),
            counts: HashMap::new(),
            unknown_count: 0,
            backend,
            scanned: false,
            last_error: None,
            revision: 0,
        }
    }

    pub(crate) fn from_detection_map(
        detected: HashMap<Option<Board>, usize>,
        backend: UsbBackend,
        revision: u64,
    ) -> Self {
        let unknown_count = detected.get(&None).copied().unwrap_or(0);
        let mut counts = HashMap::new();
        for (board, count) in detected {
            if let Some(board) = board
                && count > 0
            {
                counts.insert(board, count);
            }
        }
        let mut boards = Vec::new();
        for board in BOARD_DISPLAY_ORDER {
            if let Some(&count) = counts.get(&board) {
                for index in 0..count {
                    boards.push(ConnectedBoard::new(board, index));
                }
            }
        }
        Self {
            boards,
            counts,
            unknown_count,
            backend,
            scanned: true,
            last_error: None,
            revision,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_connected_boards(
        entries: Vec<ConnectedBoard>,
        backend: UsbBackend,
        revision: u64,
    ) -> Self {
        let mut counts: HashMap<Board, usize> = HashMap::new();
        for entry in &entries {
            let needed = entry.index + 1;
            let slot = counts.entry(entry.board).or_insert(0);
            if needed > *slot {
                *slot = needed;
            }
        }
        let mut boards = Vec::new();
        for board in BOARD_DISPLAY_ORDER {
            if let Some(&count) = counts.get(&board) {
                for index in 0..count {
                    boards.push(ConnectedBoard::new(board, index));
                }
            }
        }
        Self {
            boards,
            counts,
            unknown_count: 0,
            backend,
            scanned: true,
            last_error: None,
            revision,
        }
    }

    pub(crate) fn has_board(&self, board: Board) -> bool {
        self.counts.get(&board).copied().unwrap_or(0) > 0
    }

    pub(crate) fn has_board_at(&self, board: Board, index: usize) -> bool {
        self.counts.get(&board).copied().unwrap_or(0) > index
    }

    pub(crate) fn device_tuples(&self) -> Vec<(Board, usize)> {
        self.boards
            .iter()
            .copied()
            .map(ConnectedBoard::as_tuple)
            .collect()
    }

    /// Unique connected board names in canonical [`BOARD_DISPLAY_ORDER`].
    pub(crate) fn connected_board_names(&self) -> Vec<&'static str> {
        BOARD_DISPLAY_ORDER
            .into_iter()
            .filter(|board| self.has_board(*board))
            .map(Board::name)
            .collect()
    }

    fn same_devices_and_status(&self, other: &Self) -> bool {
        self.boards == other.boards
            && self.counts == other.counts
            && self.unknown_count == other.unknown_count
            && self.backend == other.backend
            && self.scanned == other.scanned
            && self.last_error == other.last_error
    }
}

/// Outcome of a single USB enumeration tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ScanOutcome {
    Detected(HashMap<Option<Board>, usize>),
    Error(String),
    /// Another USB operation currently holds the shared USB mutex; keep the
    /// last known snapshot intact.
    Busy,
}

type ScannerFn = dyn Fn(UsbBackend) -> ScanOutcome + Send + Sync;

#[cfg(not(test))]
fn real_usb_scan(
    backend: UsbBackend,
    has_active_sessions: &(dyn Fn() -> bool + Send + Sync),
) -> ScanOutcome {
    let _guard = match UsbUtil::lock().try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return ScanOutcome::Busy,
    };
    // Re-check after acquiring `UsbUtil::lock()` to close the TOCTOU window
    // where a worker acquires a lease, opens its handle, and drops the mutex
    // between `perform_scan_tick`'s pre-check and this lock acquisition.
    if has_active_sessions() {
        return ScanOutcome::Busy;
    }
    match UsbUtil::try_detect_attached_boards_with_backend(backend) {
        Ok(map) => ScanOutcome::Detected(map),
        Err(error) => ScanOutcome::Error(error.to_string()),
    }
}

struct ScannerControl {
    backend: UsbBackend,
    rescan_requested: bool,
    shutdown: bool,
}

struct ScanProgress {
    completed: u64,
    shutdown: bool,
}

struct BoardConnectionsCore {
    snapshot: RwLock<BoardSnapshot>,
    control: Mutex<ScannerControl>,
    wake: Condvar,
    scan_progress: Mutex<ScanProgress>,
    scan_done: Condvar,
    active_channels: Arc<Mutex<HashSet<(Board, usize, UsbChannel)>>>,
    channels_changed: Condvar,
    ui_updates: Mutex<Option<async_channel::Sender<BoardSnapshot>>>,
    scanner: Arc<ScannerFn>,
    live_scanner: bool,
}

impl BoardConnectionsCore {
    fn has_active_sessions(&self) -> bool {
        !self
            .active_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    fn request_rescan(&self) {
        {
            let mut ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.shutdown {
                return;
            }
            ctrl.rescan_requested = true;
        }
        self.wake.notify_all();
    }

    fn emit_ui_update(&self, snapshot: BoardSnapshot) {
        if let Some(tx) = self
            .ui_updates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = tx.try_send(snapshot);
        }
    }

    fn record_scan_tick_completed(&self) {
        let mut progress = self.scan_progress.lock().unwrap_or_else(|e| e.into_inner());
        progress.completed = progress.completed.wrapping_add(1);
        self.scan_done.notify_all();
    }

    fn perform_scan_tick(&self, backend: UsbBackend) {
        // Skip bus enumeration while any hardware tool holds an active USB
        // channel so open D2XX/LibUsb handles are never disturbed or falsely
        // reported as disconnected.
        if self.has_active_sessions() {
            return;
        }

        let outcome = (self.scanner)(backend);
        if matches!(outcome, ScanOutcome::Busy) || self.has_active_sessions() {
            return;
        }

        // Hold `control` across the backend check, snapshot write, and UI emission so
        // an interleaved `set_backend` cannot have its newer backend overwritten by a
        // stale in-flight scan from the previous backend.
        // Lock ordering is strictly: `control` -> `snapshot` -> `ui_updates`;
        // `scan_progress` is updated only after releasing `control` and `snapshot`.
        let committed = {
            let ctrl = self.control.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.shutdown || ctrl.backend != backend {
                false
            } else {
                let changed_snapshot = {
                    let mut snap = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
                    let next_rev = snap.revision.wrapping_add(1);
                    let next = match outcome {
                        ScanOutcome::Detected(map) => {
                            BoardSnapshot::from_detection_map(map, backend, next_rev)
                        }
                        ScanOutcome::Error(error) => BoardSnapshot {
                            boards: Vec::new(),
                            counts: HashMap::new(),
                            unknown_count: 0,
                            backend,
                            scanned: true,
                            last_error: Some(error),
                            revision: next_rev,
                        },
                        ScanOutcome::Busy => unreachable!(),
                    };
                    let changed = !snap.same_devices_and_status(&next);
                    *snap = next.clone();
                    changed.then_some(next)
                };
                if let Some(snapshot) = changed_snapshot {
                    self.emit_ui_update(snapshot);
                }
                true
            }
        };

        if committed {
            self.record_scan_tick_completed();
        }
    }
}

fn run_scanner_loop(core: Arc<BoardConnectionsCore>, interval: Duration) {
    loop {
        let backend = {
            let mut ctrl = core.control.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.shutdown {
                return;
            }
            ctrl.rescan_requested = false;
            ctrl.backend
        };

        core.perform_scan_tick(backend);

        let mut ctrl = core.control.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + interval;
        while !ctrl.shutdown && !ctrl.rescan_requested && ctrl.backend == backend {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, timeout) = core
                .wake
                .wait_timeout(ctrl, remaining)
                .unwrap_or_else(|e| e.into_inner());
            ctrl = guard;
            if timeout.timed_out() {
                break;
            }
        }
        if ctrl.shutdown {
            return;
        }
    }
}

/// RAII lease granting exclusive ownership of a single `(board, index, channel)`
/// interface (e.g. JTAG Interface A or UART Interface B) while allowing the
/// board's other channel and other attached boards to operate concurrently.
///
/// Releasing the last active lease immediately wakes the central board scanner.
pub(crate) struct UsbChannelLease {
    core: Arc<BoardConnectionsCore>,
    board: Board,
    index: usize,
    channel: UsbChannel,
}

impl UsbChannelLease {
    pub(crate) const fn board(&self) -> Board {
        self.board
    }

    pub(crate) const fn index(&self) -> usize {
        self.index
    }

    pub(crate) const fn channel(&self) -> UsbChannel {
        self.channel
    }
}

impl Drop for UsbChannelLease {
    fn drop(&mut self) {
        let became_idle = {
            let mut active = self
                .core
                .active_channels
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            active.remove(&(self.board, self.index, self.channel));
            let empty = active.is_empty();
            self.core.channels_changed.notify_all();
            empty
        };
        if became_idle {
            self.core.request_rescan();
        }
    }
}

/// Thread-safe, cloneable handle to the central board connections manager for
/// background jobs and hardware workers.
#[derive(Clone)]
pub(crate) struct BoardConnectionsHandle(Arc<BoardConnectionsCore>);

impl BoardConnectionsHandle {
    #[cfg(not(test))]
    fn start_live(backend: UsbBackend, ui_tx: async_channel::Sender<BoardSnapshot>) -> Self {
        let active_channels = Arc::new(Mutex::new(HashSet::new()));
        let active_for_scan = active_channels.clone();
        Self::start_with_scanner_and_channels(
            backend,
            BOARD_SCAN_INTERVAL,
            Some(ui_tx),
            Arc::new(move |b| {
                real_usb_scan(b, &|| {
                    !active_for_scan
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_empty()
                })
            }),
            active_channels,
        )
    }

    #[cfg(test)]
    fn start_with_scanner(
        backend: UsbBackend,
        interval: Duration,
        ui_tx: Option<async_channel::Sender<BoardSnapshot>>,
        scanner: Arc<ScannerFn>,
    ) -> Self {
        Self::start_with_scanner_and_channels(
            backend,
            interval,
            ui_tx,
            scanner,
            Arc::new(Mutex::new(HashSet::new())),
        )
    }

    fn start_with_scanner_and_channels(
        backend: UsbBackend,
        interval: Duration,
        ui_tx: Option<async_channel::Sender<BoardSnapshot>>,
        scanner: Arc<ScannerFn>,
        active_channels: Arc<Mutex<HashSet<(Board, usize, UsbChannel)>>>,
    ) -> Self {
        let core = Arc::new(BoardConnectionsCore {
            snapshot: RwLock::new(BoardSnapshot::empty(backend)),
            control: Mutex::new(ScannerControl {
                backend,
                rescan_requested: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
            scan_progress: Mutex::new(ScanProgress {
                completed: 0,
                shutdown: false,
            }),
            scan_done: Condvar::new(),
            active_channels,
            channels_changed: Condvar::new(),
            ui_updates: Mutex::new(ui_tx),
            scanner,
            live_scanner: true,
        });
        let worker_core = core.clone();
        thread::Builder::new()
            .name("alchitry-board-scanner".to_owned())
            .spawn(move || run_scanner_loop(worker_core, interval))
            .expect("spawn board connections scanner thread");
        Self(core)
    }

    #[cfg(test)]
    pub(crate) fn new_passive(backend: UsbBackend) -> Self {
        Self(Arc::new(BoardConnectionsCore {
            snapshot: RwLock::new(BoardSnapshot::empty(backend)),
            control: Mutex::new(ScannerControl {
                backend,
                rescan_requested: false,
                shutdown: false,
            }),
            wake: Condvar::new(),
            scan_progress: Mutex::new(ScanProgress {
                completed: 0,
                shutdown: false,
            }),
            scan_done: Condvar::new(),
            active_channels: Arc::new(Mutex::new(HashSet::new())),
            channels_changed: Condvar::new(),
            ui_updates: Mutex::new(None),
            scanner: Arc::new(|_| ScanOutcome::Detected(HashMap::new())),
            live_scanner: false,
        }))
    }

    /// Returns a clone of the latest board detection snapshot.
    pub(crate) fn snapshot(&self) -> BoardSnapshot {
        self.0
            .snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Returns the currently active USB backend.
    pub(crate) fn backend(&self) -> UsbBackend {
        self.0
            .control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .backend
    }

    /// Switches the active USB backend, clears stale boards/errors from the
    /// previous backend, and wakes the background scanner for an immediate rescan.
    pub(crate) fn set_backend(&self, backend: UsbBackend) {
        let mut ctrl = self.0.control.lock().unwrap_or_else(|e| e.into_inner());
        if ctrl.backend == backend {
            return;
        }
        ctrl.backend = backend;
        ctrl.rescan_requested = true;
        let updated = {
            let mut snap = self.0.snapshot.write().unwrap_or_else(|e| e.into_inner());
            let next_rev = snap.revision.wrapping_add(1);
            let next = BoardSnapshot {
                revision: next_rev,
                ..BoardSnapshot::empty(backend)
            };
            *snap = next.clone();
            next
        };
        self.0.emit_ui_update(updated);
        drop(ctrl);
        self.0.wake.notify_all();
    }

    /// Wakes the background scanner thread so the next scan runs immediately.
    pub(crate) fn request_rescan(&self) {
        self.0.request_rescan();
    }

    /// Requests a fresh scan from the central scanner thread and waits up to
    /// `timeout` for it to complete before returning the latest snapshot.
    pub(crate) fn refresh_and_snapshot(&self, timeout: Duration) -> BoardSnapshot {
        if !self.0.live_scanner {
            return self.snapshot();
        }
        // If another hardware tool currently holds an active USB channel and we
        // already have a scanned board list, return it immediately rather than
        // blocking until `timeout` waiting for a paused background scan.
        if self.0.has_active_sessions() {
            let current = self.snapshot();
            if current.scanned {
                return current;
            }
        }
        let start_seq = self
            .0
            .scan_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .completed;
        self.request_rescan();

        let deadline = Instant::now() + timeout;
        let mut progress = self
            .0
            .scan_progress
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        while progress.completed == start_seq && !progress.shutdown {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (guard, wait_result) = self
                .0
                .scan_done
                .wait_timeout(progress, remaining)
                .unwrap_or_else(|e| e.into_inner());
            progress = guard;
            if wait_result.timed_out() {
                break;
            }
        }
        drop(progress);
        self.snapshot()
    }

    /// Queries the current connected boards for a load/erase operation through
    /// the central manager.
    pub(crate) fn query_boards_for_load(&self) -> Result<BoardSnapshot, String> {
        let mut snap = self.snapshot();
        if !snap.scanned && self.0.live_scanner {
            snap = self.refresh_and_snapshot(FRESH_SCAN_TIMEOUT);
        }
        if let Some(error) = snap.last_error {
            return Err(error);
        }
        Ok(snap)
    }

    /// Acquires exclusive ownership of a single `(board, index, channel)` USB
    /// interface, waiting up to a brief grace period if the same channel is in
    /// the middle of closing.
    ///
    /// Different channels on the same board (e.g. JTAG + Serial) and different
    /// boards can be leased simultaneously without blocking one another.
    pub(crate) fn acquire_channel_lease(
        &self,
        board: Board,
        index: usize,
        channel: UsbChannel,
    ) -> Result<UsbChannelLease, String> {
        self.acquire_channel_lease_with_timeout(board, index, channel, CHANNEL_ACQUIRE_TIMEOUT)
    }

    /// Acquires exclusive ownership of `(board, index, channel)`, waiting up to
    /// `timeout` if the channel is currently busy.
    ///
    /// On [`UsbBackend::LibUsb`], different channels on the same board and
    /// different boards can be leased simultaneously. On [`UsbBackend::D2xx`],
    /// opening a channel hides its description in `FT_GetDeviceInfoList`, which
    /// shifts `.nth(index)` lookup for other boards of the same `(board, channel)`,
    /// so concurrent leases on the same `(board, channel)` across different
    /// indices are rejected on D2XX while JTAG + Serial on the same board (and
    /// different board models) remain concurrent.
    pub(crate) fn acquire_channel_lease_with_timeout(
        &self,
        board: Board,
        index: usize,
        channel: UsbChannel,
        timeout: Duration,
    ) -> Result<UsbChannelLease, String> {
        let key = (board, index, channel);
        let backend = self.backend();
        let deadline = Instant::now() + timeout;
        let mut active = self
            .0
            .active_channels
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        loop {
            let conflict_message = if active.contains(&key) {
                Some(format!(
                    "{} · {} {} interface is already in use by another tool.",
                    board.name(),
                    index + 1,
                    channel.label()
                ))
            } else if backend == UsbBackend::D2xx
                && active.iter().any(|&(b, _, ch)| b == board && ch == channel)
            {
                Some(format!(
                    "Another {} {} interface is already open on the D2XX backend.",
                    board.name(),
                    channel.label()
                ))
            } else {
                None
            };

            if conflict_message.is_none() {
                active.insert(key);
                return Ok(UsbChannelLease {
                    core: self.0.clone(),
                    board,
                    index,
                    channel,
                });
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(conflict_message.unwrap());
            }
            let (guard, wait_result) = self
                .0
                .channels_changed
                .wait_timeout(active, remaining)
                .unwrap_or_else(|e| e.into_inner());
            active = guard;
            if wait_result.timed_out() {
                if active.contains(&key) {
                    return Err(format!(
                        "{} · {} {} interface is already in use by another tool.",
                        board.name(),
                        index + 1,
                        channel.label()
                    ));
                }
                if backend == UsbBackend::D2xx
                    && active.iter().any(|&(b, _, ch)| b == board && ch == channel)
                {
                    return Err(format!(
                        "Another {} {} interface is already open on the D2XX backend.",
                        board.name(),
                        channel.label()
                    ));
                }
            }
        }
    }

    /// Opens the serial interface (Channel B) for `lease` using the manager's
    /// active USB backend.
    ///
    /// Acquires `UsbUtil::lock()` only while enumerating and opening the USB
    /// interface so JTAG and UART sessions can run concurrently.
    pub(crate) fn open_serial_in_session(
        &self,
        lease: &UsbChannelLease,
    ) -> Result<Box<dyn SerialDevice>, String> {
        if lease.channel() != UsbChannel::Serial {
            return Err("Internal error: expected a serial channel lease".to_owned());
        }
        let backend = self.backend();
        let _usb_guard = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        UsbUtil::open_serial_with_backend(lease.board(), lease.index(), backend)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "Could not open {} serial device {}",
                    lease.board().name(),
                    lease.index() + 1
                )
            })
    }

    /// Opens the FTDI/JTAG interface (Channel A) for `lease` using the
    /// manager's active USB backend.
    ///
    /// Acquires `UsbUtil::lock()` only while enumerating and opening the USB
    /// interface so JTAG and UART sessions can run concurrently.
    pub(crate) fn open_ftdi_in_session(
        &self,
        lease: &UsbChannelLease,
    ) -> Result<Box<dyn Ftdi>, String> {
        if lease.channel() != UsbChannel::Jtag {
            return Err("Internal error: expected a JTAG channel lease".to_owned());
        }
        let backend = self.backend();
        let _usb_guard = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        UsbUtil::open_ftdi_device_with_backend(Some(lease.board()), lease.index(), backend)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| {
                format!(
                    "Could not open {} JTAG device {}",
                    lease.board().name(),
                    lease.index() + 1
                )
            })
    }

    /// Loads a bitstream file onto `(board, board_index)` using the manager's
    /// active USB backend, claiming the board's JTAG channel for the duration
    /// of the load and scheduling a rescan when all sessions are idle.
    pub(crate) fn load_file(
        &self,
        board: Board,
        board_index: usize,
        path: &Path,
        flash: bool,
    ) -> alchitry_interface::Result<bool> {
        let _lease = self
            .acquire_channel_lease_with_timeout(
                board,
                board_index,
                UsbChannel::Jtag,
                LOAD_CHANNEL_WAIT_TIMEOUT,
            )
            .map_err(InterfaceError::Timeout)?;
        alchitry_interface::load_file_with_backend(board, board_index, path, flash, self.backend())
    }

    /// Erases flash on `(board, board_index)` using the manager's active USB
    /// backend, claiming the board's JTAG channel for the duration of the erase
    /// and scheduling a rescan when all sessions are idle.
    pub(crate) fn erase(
        &self,
        board: Board,
        board_index: usize,
    ) -> alchitry_interface::Result<bool> {
        let _lease = self
            .acquire_channel_lease_with_timeout(
                board,
                board_index,
                UsbChannel::Jtag,
                LOAD_CHANNEL_WAIT_TIMEOUT,
            )
            .map_err(InterfaceError::Timeout)?;
        alchitry_interface::erase_with_backend(board, board_index, self.backend())
    }

    pub(crate) fn shutdown(&self) {
        {
            let mut ctrl = self.0.control.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.shutdown = true;
        }
        self.0.wake.notify_all();
        {
            let mut progress = self
                .0
                .scan_progress
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            progress.shutdown = true;
        }
        self.0.scan_done.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn set_devices_for_test(&self, devices: Vec<ConnectedBoard>) -> BoardSnapshot {
        let backend = self.backend();
        let next = {
            let mut snap = self.0.snapshot.write().unwrap_or_else(|e| e.into_inner());
            let next_rev = snap.revision.wrapping_add(1);
            let next = BoardSnapshot::from_connected_boards(devices, backend, next_rev);
            *snap = next.clone();
            next
        };
        self.0.emit_ui_update(next.clone());
        next
    }
}

struct GlobalBoardConnections {
    entity: Entity<BoardConnections>,
}

impl Global for GlobalBoardConnections {}

/// GPUI entity representing the central board connections manager for the
/// running application. Views observe this entity via `cx.observe(...)` to react
/// automatically whenever boards connect, disconnect, or the USB backend changes.
pub(crate) struct BoardConnections {
    handle: BoardConnectionsHandle,
    snapshot: BoardSnapshot,
    _receiver_task: Option<Task<()>>,
}

impl BoardConnections {
    /// Initializes (if not already present) and returns the application-wide
    /// central board connections manager.
    pub(crate) fn init(cx: &mut App) -> Entity<Self> {
        if let Some(existing) = cx.try_global::<GlobalBoardConnections>() {
            return existing.entity.clone();
        }
        let entity = cx.new(Self::new);
        cx.set_global(GlobalBoardConnections {
            entity: entity.clone(),
        });
        entity
    }

    /// Returns the application-wide central board connections manager,
    /// initializing it on demand if needed.
    pub(crate) fn global(cx: &mut App) -> Entity<Self> {
        Self::init(cx)
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let backend = preferred_backend();
        #[cfg(not(test))]
        {
            let (ui_tx, ui_rx) = async_channel::unbounded();
            let handle = BoardConnectionsHandle::start_live(backend, ui_tx);
            let snapshot = handle.snapshot();
            let receiver_task = cx.spawn(async move |this, cx| {
                while let Ok(mut latest) = ui_rx.recv().await {
                    while let Ok(newer) = ui_rx.try_recv() {
                        latest = newer;
                    }
                    let alive = this
                        .update(cx, |manager, cx| {
                            manager.snapshot = latest;
                            cx.notify();
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            });
            Self {
                handle,
                snapshot,
                _receiver_task: Some(receiver_task),
            }
        }
        #[cfg(test)]
        {
            let _ = cx;
            let handle = BoardConnectionsHandle::new_passive(backend);
            let snapshot = handle.snapshot();
            Self {
                handle,
                snapshot,
                _receiver_task: None,
            }
        }
    }

    pub(crate) fn snapshot(&self) -> &BoardSnapshot {
        &self.snapshot
    }

    pub(crate) fn backend(&self) -> UsbBackend {
        self.snapshot.backend
    }

    pub(crate) fn handle(&self) -> BoardConnectionsHandle {
        self.handle.clone()
    }

    pub(crate) fn set_backend(&mut self, backend: UsbBackend, cx: &mut Context<Self>) {
        if self.snapshot.backend == backend {
            return;
        }
        self.handle.set_backend(backend);
        self.snapshot = self.handle.snapshot();
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_devices_for_test(devices: Vec<ConnectedBoard>, cx: &mut App) {
        let entity = Self::global(cx);
        entity.update(cx, |manager, cx| {
            manager.snapshot = manager.handle.set_devices_for_test(devices);
            cx.notify();
        });
    }

    #[cfg(test)]
    pub(crate) fn set_boards_for_test(boards: &[Board], cx: &mut App) {
        let mut counts: HashMap<Board, usize> = HashMap::new();
        let mut connected = Vec::with_capacity(boards.len());
        for &board in boards {
            let index = counts.entry(board).or_insert(0);
            connected.push(ConnectedBoard::new(board, *index));
            *index += 1;
        }
        Self::set_devices_for_test(connected, cx);
    }
}

impl Drop for BoardConnections {
    fn drop(&mut self) {
        self.handle.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, Instant},
    };

    use alchitry_boards::Board;
    use alchitry_interface::UsbBackend;

    use super::{
        BOARD_SCAN_INTERVAL, BoardConnectionsHandle, BoardSnapshot, ConnectedBoard, ScanOutcome,
    };

    #[test]
    fn scan_interval_is_quarter_second() {
        assert_eq!(BOARD_SCAN_INTERVAL, Duration::from_millis(250));
    }

    #[test]
    fn snapshot_orders_boards_canonically_and_tracks_counts_and_unknowns() {
        let mut detected = HashMap::new();
        detected.insert(Some(Board::Cu), 1);
        detected.insert(Some(Board::Au), 2);
        detected.insert(Some(Board::CuV2), 1);
        detected.insert(None, 3);

        let snap = BoardSnapshot::from_detection_map(detected, UsbBackend::LibUsb, 1);
        assert!(snap.scanned);
        assert_eq!(snap.unknown_count, 3);
        assert_eq!(
            snap.boards,
            vec![
                ConnectedBoard::new(Board::CuV2, 0),
                ConnectedBoard::new(Board::Au, 0),
                ConnectedBoard::new(Board::Au, 1),
                ConnectedBoard::new(Board::Cu, 0),
            ]
        );
        assert!(snap.has_board(Board::Au));
        assert!(snap.has_board_at(Board::Au, 1));
        assert!(!snap.has_board_at(Board::Au, 2));
        assert!(!snap.has_board(Board::AuPlus));
        assert_eq!(
            snap.connected_board_names(),
            vec!["Alchitry Cu V2", "Alchitry Au", "Alchitry Cu"]
        );
    }

    #[test]
    fn background_scanner_polls_periodically_deduplicates_updates_and_preserves_snapshot_when_busy()
    {
        let state = Arc::new(Mutex::new(ScanOutcome::Detected(HashMap::from([(
            Some(Board::Au),
            1usize,
        )]))));
        let scan_count = Arc::new(AtomicUsize::new(0));
        let (ui_tx, ui_rx) = async_channel::unbounded();

        let state_for_scanner = state.clone();
        let count_for_scanner = scan_count.clone();
        let handle = BoardConnectionsHandle::start_with_scanner(
            UsbBackend::LibUsb,
            Duration::from_millis(20),
            Some(ui_tx),
            Arc::new(move |_backend| {
                count_for_scanner.fetch_add(1, Ordering::SeqCst);
                state_for_scanner.lock().unwrap().clone()
            }),
        );

        // Initial scan emits one snapshot with Au.
        let first = ui_rx
            .recv_blocking_timeout(Duration::from_secs(1))
            .expect("initial scan should emit snapshot");
        assert!(first.has_board(Board::Au));
        assert_eq!(first.boards, vec![ConnectedBoard::new(Board::Au, 0)]);

        // Wait for several periodic ticks with unchanged hardware: no duplicate UI notifications.
        let deadline = Instant::now() + Duration::from_secs(1);
        while scan_count.load(Ordering::SeqCst) < 4 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(scan_count.load(Ordering::SeqCst) >= 4);
        assert!(
            ui_rx.try_recv().is_err(),
            "unchanged scans should not spam UI updates"
        );

        // While USB is busy, scanner skips without erasing known boards.
        *state.lock().unwrap() = ScanOutcome::Busy;
        let busy_start = scan_count.load(Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(1);
        while scan_count.load(Ordering::SeqCst) < busy_start + 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(handle.snapshot().has_board(Board::Au));
        assert!(ui_rx.try_recv().is_err());

        // Plugging in a different board emits an update automatically.
        *state.lock().unwrap() =
            ScanOutcome::Detected(HashMap::from([(Some(Board::CuV2), 2usize)]));
        let updated = ui_rx
            .recv_blocking_timeout(Duration::from_secs(1))
            .expect("changed boards should emit snapshot");
        assert!(!updated.has_board(Board::Au));
        assert!(updated.has_board_at(Board::CuV2, 1));

        // Scan errors clear detected boards and surface the error message.
        *state.lock().unwrap() = ScanOutcome::Error("usb bus error".to_owned());
        let errored = ui_rx
            .recv_blocking_timeout(Duration::from_secs(1))
            .expect("scan error should emit snapshot");
        assert!(errored.boards.is_empty());
        assert_eq!(errored.last_error.as_deref(), Some("usb bus error"));
        assert_eq!(handle.query_boards_for_load().unwrap_err(), "usb bus error");

        // Switching backend wakes the scanner immediately and passes the new backend.
        let seen_backend = Arc::new(Mutex::new(None));
        let seen_backend_clone = seen_backend.clone();
        let handle2 = BoardConnectionsHandle::start_with_scanner(
            UsbBackend::LibUsb,
            Duration::from_secs(60),
            None,
            Arc::new(move |backend| {
                *seen_backend_clone.lock().unwrap() = Some(backend);
                ScanOutcome::Detected(HashMap::new())
            }),
        );
        let _ = handle2.refresh_and_snapshot(Duration::from_secs(1));
        assert_eq!(*seen_backend.lock().unwrap(), Some(UsbBackend::LibUsb));
        handle2.set_backend(UsbBackend::D2xx);
        let snap2 = handle2.refresh_and_snapshot(Duration::from_secs(1));
        assert_eq!(snap2.backend, UsbBackend::D2xx);
        assert_eq!(*seen_backend.lock().unwrap(), Some(UsbBackend::D2xx));

        handle.shutdown();
        handle2.shutdown();
    }

    #[test]
    fn switching_backend_mid_scan_discards_stale_results_and_clears_old_boards() {
        let (entered_tx, entered_rx) = async_channel::bounded::<UsbBackend>(4);
        let (release_tx, release_rx) = async_channel::bounded::<()>(4);
        let (ui_tx, ui_rx) = async_channel::unbounded();

        let first_scan_released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let first_scan_flag = first_scan_released.clone();
        let handle = BoardConnectionsHandle::start_with_scanner(
            UsbBackend::LibUsb,
            Duration::from_secs(60),
            Some(ui_tx),
            Arc::new(move |backend| match backend {
                UsbBackend::LibUsb => {
                    let _ = entered_tx.send_blocking(backend);
                    if !first_scan_flag.swap(true, Ordering::SeqCst) {
                        let _ = release_rx.recv_blocking();
                    }
                    ScanOutcome::Detected(HashMap::from([(Some(Board::Au), 1usize)]))
                }
                UsbBackend::D2xx => {
                    let _ = entered_tx.send_blocking(backend);
                    ScanOutcome::Detected(HashMap::from([(Some(Board::CuV2), 1usize)]))
                }
            }),
        );

        // Wait until the initial LibUsb scan is actively in flight.
        assert_eq!(
            entered_rx.recv_blocking_timeout(Duration::from_secs(1)),
            Some(UsbBackend::LibUsb)
        );

        // Switch to D2xx while the LibUsb scan is blocked in flight.
        handle.set_backend(UsbBackend::D2xx);
        let after_switch = handle.snapshot();
        assert_eq!(after_switch.backend, UsbBackend::D2xx);
        assert!(!after_switch.scanned);
        assert!(after_switch.boards.is_empty());

        // Release the stale LibUsb scan: it must be discarded and must not revert backend or inject Au.
        release_tx.send_blocking(()).unwrap();

        // The scanner loop should then immediately run a D2xx scan and publish CuV2.
        assert_eq!(
            entered_rx.recv_blocking_timeout(Duration::from_secs(1)),
            Some(UsbBackend::D2xx)
        );
        let deadline = Instant::now() + Duration::from_secs(1);
        while !handle.snapshot().scanned && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }

        let final_snap = handle.snapshot();
        assert_eq!(final_snap.backend, UsbBackend::D2xx);
        assert!(final_snap.scanned);
        assert!(!final_snap.has_board(Board::Au));
        assert!(final_snap.has_board(Board::CuV2));

        // Verify no UI update emitted after the switch ever reverted back to LibUsb / Au.
        let mut updates = Vec::new();
        while let Ok(snap) = ui_rx.try_recv() {
            updates.push(snap);
        }
        assert!(
            updates.iter().all(|s| !s.has_board(Board::Au)),
            "stale LibUsb scan must never leak into UI updates: {updates:?}"
        );

        handle.shutdown();
    }

    #[test]
    fn jtag_and_serial_leases_can_be_held_simultaneously_on_same_board() {
        use super::UsbChannel;

        let scan_count = Arc::new(AtomicUsize::new(0));
        let count_for_scanner = scan_count.clone();
        let handle = BoardConnectionsHandle::start_with_scanner(
            UsbBackend::LibUsb,
            Duration::from_millis(20),
            None,
            Arc::new(move |_backend| {
                count_for_scanner.fetch_add(1, Ordering::SeqCst);
                ScanOutcome::Detected(HashMap::from([(Some(Board::Au), 2usize)]))
            }),
        );

        let snap = handle.refresh_and_snapshot(Duration::from_secs(1));
        assert!(snap.has_board_at(Board::Au, 0));
        assert!(snap.has_board_at(Board::Au, 1));

        // Acquire JTAG and Serial on the SAME board concurrently (Hardware Debugger + Serial Terminal).
        let jtag_lease = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                0,
                UsbChannel::Jtag,
                Duration::from_millis(10),
            )
            .expect("JTAG lease should succeed");
        let serial_lease = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                0,
                UsbChannel::Serial,
                Duration::from_millis(10),
            )
            .expect("Serial lease on same board must succeed alongside JTAG");

        // A second board's Serial channel also succeeds concurrently.
        let second_board_serial = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                1,
                UsbChannel::Serial,
                Duration::from_millis(10),
            )
            .expect("Serial lease on second board must succeed");

        // Contending on the SAME (board, index, channel) fails cleanly with a descriptive error.
        let dup_err = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                0,
                UsbChannel::Serial,
                Duration::from_millis(20),
            )
            .err()
            .expect("duplicate serial lease on same board must fail");
        assert!(
            dup_err.contains("Alchitry Au · 1 serial interface is already in use"),
            "unexpected error: {dup_err}"
        );

        // Background scanner stays paused while leases are active, and refresh_and_snapshot
        // returns the cached scanned snapshot immediately without blocking.
        let scans_while_active_start = scan_count.load(Ordering::SeqCst);
        let fast_start = Instant::now();
        let cached = handle.refresh_and_snapshot(Duration::from_millis(500));
        assert!(cached.has_board_at(Board::Au, 0));
        assert!(
            fast_start.elapsed() < Duration::from_millis(200),
            "refresh_and_snapshot should not stall while another channel is active"
        );
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            scan_count.load(Ordering::SeqCst) <= scans_while_active_start + 1,
            "scanner should pause while any USB channel lease is held"
        );

        // Waiting acquirer unblocks promptly as soon as the holding lease drops.
        let waiter_handle = handle.clone();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            drop(serial_lease);
        });
        let handed_off = waiter_handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                0,
                UsbChannel::Serial,
                Duration::from_millis(500),
            )
            .expect("serial lease should hand off cleanly once dropped");
        releaser.join().unwrap();

        // Dropping all leases wakes the background scanner automatically.
        let scans_before_idle = scan_count.load(Ordering::SeqCst);
        drop(handed_off);
        drop(second_board_serial);
        drop(jtag_lease);

        let deadline = Instant::now() + Duration::from_secs(1);
        while scan_count.load(Ordering::SeqCst) <= scans_before_idle && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            scan_count.load(Ordering::SeqCst) > scans_before_idle,
            "releasing the last lease must wake the background scanner"
        );

        handle.shutdown();
    }

    #[test]
    fn d2xx_allows_jtag_plus_serial_on_same_board_but_prevents_same_channel_index_shift() {
        use super::UsbChannel;

        let handle = BoardConnectionsHandle::new_passive(UsbBackend::D2xx);

        // JTAG (Channel A) + Serial (Channel B) on the same board are disjoint D2XX entries.
        let jtag0 = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                0,
                UsbChannel::Jtag,
                Duration::from_millis(10),
            )
            .expect("JTAG on Au · 1 should succeed");
        let serial0 = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                0,
                UsbChannel::Serial,
                Duration::from_millis(10),
            )
            .expect("Serial on Au · 1 should succeed alongside JTAG on D2XX");

        // Different board model on the same channel is also safe on D2XX.
        let cu_jtag = handle
            .acquire_channel_lease_with_timeout(
                Board::CuV2,
                0,
                UsbChannel::Jtag,
                Duration::from_millis(10),
            )
            .expect("different board model JTAG should succeed on D2XX");

        // A second board of the SAME model on the SAME channel must be rejected on D2XX
        // because FT_GetDeviceInfoList hides opened descriptions and shifts indices.
        let same_model_jtag_err = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                1,
                UsbChannel::Jtag,
                Duration::from_millis(10),
            )
            .err()
            .expect("second Au JTAG on D2XX must be rejected");
        assert!(
            same_model_jtag_err.contains("Another Alchitry Au JTAG interface is already open"),
            "unexpected error: {same_model_jtag_err}"
        );

        let same_model_serial_err = handle
            .acquire_channel_lease_with_timeout(
                Board::Au,
                1,
                UsbChannel::Serial,
                Duration::from_millis(10),
            )
            .err()
            .expect("second Au Serial on D2XX must be rejected");
        assert!(
            same_model_serial_err.contains("Another Alchitry Au serial interface is already open"),
            "unexpected error: {same_model_serial_err}"
        );

        drop(cu_jtag);
        drop(serial0);
        drop(jtag0);
    }

    trait RecvTimeoutExt<T> {
        fn recv_blocking_timeout(&self, timeout: Duration) -> Option<T>;
    }

    impl<T> RecvTimeoutExt<T> for async_channel::Receiver<T> {
        fn recv_blocking_timeout(&self, timeout: Duration) -> Option<T> {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if let Ok(value) = self.try_recv() {
                    return Some(value);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            self.try_recv().ok()
        }
    }
}
