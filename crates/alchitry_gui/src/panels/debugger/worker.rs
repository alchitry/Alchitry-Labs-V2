//! Background USB/JTAG/SPI worker for live Hardware Debugger sessions.
//!
//! Performs all USB/JTAG I/O, stream decoding, incremental waveform construction,
//! and link bandwidth / overflow telemetry completely off the UI thread, publishing
//! ready-to-render `Arc<LoadedWaveform>` frames through a latest-slot mailbox at
//! up to 144 Hz oscilloscope cadence.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_interface::{
    XilinxInstruction, XilinxJtag,
    debugger::{
        CAP_BIT_EXACT, CAP_BITSTREAM_RLE, CAP_COMPACTOR, CAP_POW2_PACK, CAP_WORD_RLE, CaptureState,
        CoreInfo, CoreStatus, DEFAULT_MAX_SPARSE_TRANSITIONS, DebugClient, DebugProfile,
        DebugTransport, DecodedCapture, DecodedSample, JtagDebugTransport, MICRO_FRAME_BYTES,
        SLOTS_PER_FRAME, StreamBurst, StreamingCaptureDecoder, TriggerRule,
        decode_balanced_stream_sparse, decode_full_paged_bitstream_sparse,
        decode_full_raw_bitstream_sparse, decode_simple_raw_sparse,
    },
};
use alchitry_waveform::{
    HardwareSignalSpec, LoadedWaveform, StreamingWaveformBuilder, ValueRadix, hardware_overflow_gap,
};

use crate::services::board_connections::{BoardConnectionsHandle, UsbChannel, UsbChannelLease};

/// 63 micro-frames = 4,033 bytes (1 cmd + 4,032 payload), fitting inside a
/// single 4,080-byte FT2232H MPSSE burst (~2.3 ms at 15 MHz TCK, up to 945
/// 32-bit stream words per poll).
const STREAM_POLL_FRAMES: usize = 63;
/// Target ~144 Hz oscilloscope refresh cadence for live streaming frames.
const STREAM_UI_UPDATE_INTERVAL: Duration = Duration::from_millis(7);
/// Periodic telemetry refresh while streaming is idle so bandwidth decays smoothly to 0%.
const STREAM_TELEMETRY_IDLE_INTERVAL: Duration = Duration::from_millis(100);
const STREAM_IDLE_POLL_SLEEP: Duration = Duration::from_millis(2);
const TRIGGER_POLL_INTERVAL: Duration = Duration::from_millis(25);
const BANDWIDTH_WINDOW: Duration = Duration::from_millis(350);
const MIN_BURST_CAL_DURATION: Duration = Duration::from_micros(200);
/// Minimum allowed JTAG TCK frequency (Hz) for debugger transport configuration and bandwidth math.
const MIN_JTAG_TCK_HZ: u32 = 100_000;
/// Nominal SPI clock frequency (Hz) used for theoretical SPI link ceiling calculations.
const SPI_CLOCK_HZ: f64 = 30_000_000.0;
/// Hold duration for the active "DROPPING" alert after an overflow edge or drop-counter increment.
const DROP_HOLD_DURATION: Duration = Duration::from_secs(1);
/// Low-rate cadence for polling `REG_DROPPED_TOTAL` (1 non-destructive reg read) once overflow is seen.
const DROPPED_CYCLES_POLL_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DebuggerTransportMode {
    Jtag { tck_hz: u32, chain: u8 },
    Spi,
}

impl DebuggerTransportMode {
    /// Theoretical maximum payload throughput in bytes/second for 64-byte micro-frames
    /// carrying 60 bytes (15 x 32-bit words) of payload plus the 1-byte burst opcode.
    pub(crate) fn theoretical_payload_bytes_per_sec(self) -> f64 {
        let clock_hz = match self {
            Self::Jtag { tck_hz, .. } => f64::from(tck_hz.max(MIN_JTAG_TCK_HZ)),
            Self::Spi => SPI_CLOCK_HZ,
        };
        let wire_bytes_per_burst = (1 + STREAM_POLL_FRAMES * MICRO_FRAME_BYTES) as f64;
        let payload_bytes_per_burst = (STREAM_POLL_FRAMES * SLOTS_PER_FRAME * 4) as f64;
        (clock_hz / 8.0) * (payload_bytes_per_burst / wire_bytes_per_burst)
    }
}

/// Real-time link bandwidth utilization and dropped-data telemetry for streaming captures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct StreamTelemetry {
    /// Measured live payload throughput in bytes/second over a rolling window.
    pub(crate) bytes_per_sec: f64,
    /// Available link payload capacity in bytes/second (calibrated against real burst timing
    /// and capped at the theoretical wire ceiling for the configured TCK/SPI clock).
    pub(crate) max_bytes_per_sec: f64,
    /// Normalized link bandwidth utilization in `0.0..=1.0`.
    pub(crate) utilization: f32,
    /// Peak normalized utilization observed during the current capture session (`0.0..=1.0`).
    pub(crate) peak_utilization: f32,
    /// Rolling micro-frame slot occupancy ratio (`valid_slots / total_slots`) in `0.0..=1.0`.
    pub(crate) slot_fill: f32,
    /// Total valid 32-bit words received in this streaming session.
    pub(crate) total_words: u64,
    /// Latched indicator that the FPGA FIFO reported an overflow (`MicroFrame.flags[3]`) or
    /// dropped cycles at any point during this session.
    pub(crate) overflow_seen: bool,
    /// Active drop indicator held briefly after an overflow rising edge or `REG_DROPPED_TOTAL` increment.
    pub(crate) dropping_now: bool,
    /// Exact dropped cycle count from `REG_DROPPED_TOTAL` (polled at low rate after overflow and on stop).
    pub(crate) dropped_cycles: u32,
    /// Number of micro-frame sequence discontinuities detected within bursts (wire/framing integrity).
    pub(crate) seq_gaps: u32,
    /// True while actively streaming from the hardware core.
    pub(crate) streaming: bool,
}

impl StreamTelemetry {
    /// Returns `true` if the FPGA stream FIFO reported an overflow or dropped cycles.
    pub(crate) fn has_drops(&self) -> bool {
        self.overflow_seen || self.dropped_cycles > 0
    }

    /// Returns `true` if intra-burst micro-frame sequence discontinuities (link framing errors) occurred.
    pub(crate) fn has_link_errors(&self) -> bool {
        self.seq_gaps > 0
    }
}

/// Formats a byte rate into concise engineering units (`0 B/s`, `412 KB/s`, `1.54 MB/s`).
pub(crate) fn format_bandwidth_bps(bytes_per_sec: f64) -> String {
    if !bytes_per_sec.is_finite() || bytes_per_sec <= 0.5 {
        return "0 B/s".to_owned();
    }
    if bytes_per_sec < 1_000.0 {
        format!("{:.0} B/s", bytes_per_sec)
    } else if bytes_per_sec < 1_000_000.0 {
        let kb = bytes_per_sec / 1_000.0;
        if kb < 10.0 {
            format!("{kb:.2} KB/s")
        } else if kb < 100.0 {
            format!("{kb:.1} KB/s")
        } else {
            format!("{kb:.0} KB/s")
        }
    } else {
        let mb = bytes_per_sec / 1_000_000.0;
        if mb < 10.0 {
            format!("{mb:.2} MB/s")
        } else {
            format!("{mb:.1} MB/s")
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct BurstSample {
    started_at: Instant,
    ended_at: Instant,
    valid_bytes: u64,
    total_slot_bytes: u64,
    /// True when the poll drained at least one full micro-frame (`>= SLOTS_PER_FRAME`),
    /// meaning the worker skipped its idle sleep and polled back-to-back without yielding.
    continuous_poll: bool,
}

/// Rolling-window link bandwidth & drop telemetry calculator owned by the worker thread.
pub(crate) struct StreamBandwidthTracker {
    theoretical_max_bps: f64,
    measured_cap_bps: Option<f64>,
    started_at: Instant,
    samples: VecDeque<BurstSample>,
    peak_utilization: f32,
    total_words: u64,
    overflow_seen: bool,
    last_drop_event_at: Option<Instant>,
    last_dropped_cycles: u32,
    total_seq_gaps: u32,
}

impl StreamBandwidthTracker {
    pub(crate) fn new(theoretical_max_bps: f64, started_at: Instant) -> Self {
        Self {
            theoretical_max_bps: theoretical_max_bps.max(1.0),
            measured_cap_bps: None,
            started_at,
            samples: VecDeque::with_capacity(256),
            peak_utilization: 0.0,
            total_words: 0,
            overflow_seen: false,
            last_drop_event_at: None,
            last_dropped_cycles: 0,
            total_seq_gaps: 0,
        }
    }

    pub(crate) fn record_burst(
        &mut self,
        burst: &StreamBurst,
        started_at: Instant,
        ended_at: Instant,
        continuous_poll: bool,
    ) -> bool {
        let prev_overflow = self.overflow_seen;
        self.overflow_seen |= burst.any_overflow;
        let just_overflowed = !prev_overflow && self.overflow_seen;
        if just_overflowed {
            self.last_drop_event_at = Some(ended_at);
        }
        self.total_words = self.total_words.saturating_add(burst.valid_slots as u64);
        self.total_seq_gaps = self.total_seq_gaps.saturating_add(burst.seq_gaps);

        let valid_bytes = (burst.valid_slots as u64).saturating_mul(4);
        let total_slot_bytes = (burst.total_slots as u64).saturating_mul(4);
        let burst_duration = ended_at.saturating_duration_since(started_at);

        // Calibrate effective link capacity from real transport burst duration so
        // USB turnaround overhead is reflected accurately in utilization %.
        if total_slot_bytes > 0 && burst_duration >= MIN_BURST_CAL_DURATION {
            let instant_cap = total_slot_bytes as f64 / burst_duration.as_secs_f64();
            let clamped =
                instant_cap.clamp(self.theoretical_max_bps * 0.10, self.theoretical_max_bps);
            self.measured_cap_bps = Some(match self.measured_cap_bps {
                Some(prev) => prev * 0.85 + clamped * 0.15,
                None => clamped,
            });
        }

        self.samples.push_back(BurstSample {
            started_at,
            ended_at,
            valid_bytes,
            total_slot_bytes,
            continuous_poll,
        });
        self.prune(ended_at);
        just_overflowed
    }

    fn prune(&mut self, now: Instant) {
        while let Some(front) = self.samples.front() {
            if now.saturating_duration_since(front.ended_at) > BANDWIDTH_WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    pub(crate) fn snapshot(
        &mut self,
        now: Instant,
        streaming: bool,
        dropped_cycles: u32,
        just_overflowed: bool,
    ) -> StreamTelemetry {
        self.prune(now);
        if dropped_cycles > self.last_dropped_cycles {
            self.last_dropped_cycles = dropped_cycles;
            self.overflow_seen = true;
            self.last_drop_event_at = Some(now);
        } else if dropped_cycles > 0 {
            self.overflow_seen = true;
        }
        if just_overflowed {
            self.last_drop_event_at = Some(now);
        }
        let max_bytes_per_sec = self.measured_cap_bps.unwrap_or(self.theoretical_max_bps);

        let mut window_valid_bytes = 0u64;
        let mut window_total_slot_bytes = 0u64;
        let mut any_continuous_poll = false;
        for s in &self.samples {
            window_valid_bytes = window_valid_bytes.saturating_add(s.valid_bytes);
            window_total_slot_bytes = window_total_slot_bytes.saturating_add(s.total_slot_bytes);
            any_continuous_poll |= s.continuous_poll;
        }

        // Measure elapsed duration from the oldest retained burst's start timestamp so its
        // payload bytes are matched to its full duration without a 1-burst fencepost bias.
        let window_secs = if let Some(first) = self.samples.front() {
            let span = now
                .saturating_duration_since(first.started_at)
                .as_secs_f64();
            let since_start = now.saturating_duration_since(self.started_at).as_secs_f64();
            span.max(since_start.min(BANDWIDTH_WINDOW.as_secs_f64()))
                .max(0.05)
        } else {
            BANDWIDTH_WINDOW.as_secs_f64()
        };

        let bytes_per_sec = if streaming {
            (window_valid_bytes as f64 / window_secs).min(self.theoretical_max_bps)
        } else {
            0.0
        };

        let slot_fill = if streaming && window_total_slot_bytes > 0 {
            (window_valid_bytes as f64 / window_total_slot_bytes as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        let rate_util = if streaming && max_bytes_per_sec > 0.0 {
            (bytes_per_sec / max_bytes_per_sec).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };

        // When polling back-to-back without idle sleeps, slot occupancy directly measures
        // link saturation even if USB turnaround limits raw rate slightly below theoretical TCK.
        let utilization = if streaming && any_continuous_poll {
            rate_util.max(slot_fill).clamp(0.0, 1.0)
        } else {
            rate_util
        };
        if streaming {
            self.peak_utilization = self.peak_utilization.max(utilization);
        }

        // MicroFrame.flags[3] (`overflow_reg`) is sticky until re-arm, so drive `dropping_now`
        // strictly from recent drop events (initial rising edge or `REG_DROPPED_TOTAL` growth)
        // held for `DROP_HOLD_DURATION` rather than latching forever.
        let dropping_now = streaming
            && self
                .last_drop_event_at
                .is_some_and(|t| now.saturating_duration_since(t) <= DROP_HOLD_DURATION);

        StreamTelemetry {
            bytes_per_sec,
            max_bytes_per_sec,
            utilization,
            peak_utilization: self.peak_utilization,
            slot_fill,
            total_words: self.total_words,
            overflow_seen: self.overflow_seen,
            dropping_now,
            dropped_cycles,
            seq_gaps: self.total_seq_gaps,
            streaming,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ArmCaptureRequest {
    pub(crate) enable_mask: Vec<bool>,
    pub(crate) trigger_rules: Vec<TriggerRule>,
    pub(crate) post_trigger_words: u16,
    pub(crate) holdoff_count: u16,
    pub(crate) decim_div: u32,
    pub(crate) rle_enabled: bool,
    pub(crate) delta_enabled: bool,
    pub(crate) stream_mode: bool,
    pub(crate) signal_specs: Vec<HardwareSignalSpec>,
    pub(crate) clock_period_ps: u64,
    pub(crate) cycle_mode: bool,
}

/// Ready-to-render capture or streaming snapshot prepared entirely on the background worker thread.
#[derive(Clone, Debug)]
pub(crate) struct StreamingFrame {
    pub(crate) status: CoreStatus,
    pub(crate) waveform: Arc<LoadedWaveform>,
    pub(crate) cycle_mode: bool,
    pub(crate) captured_samples: u64,
    pub(crate) dropped_cycles: u32,
    pub(crate) telemetry: Option<StreamTelemetry>,
    pub(crate) streaming_update: bool,
}

/// Mutex-guarded latest-frame mailbox shared between the background streaming worker
/// and the UI thread, paired with an atomic occupancy flag for O(1) worker backpressure.
///
/// The worker checks [`Self::is_pending`] before building a new snapshot so unconsumed
/// frames never steal JTAG polling time, and any replaced frame is dropped *after*
/// releasing the mutex so `Arc<LoadedWaveform>` deallocation never holds the lock.
#[derive(Default)]
pub(crate) struct StreamingFrameSlot {
    latest: Mutex<Option<StreamingFrame>>,
    pending: AtomicBool,
}

impl StreamingFrameSlot {
    /// Returns `true` if a previously published frame has not yet been consumed by the UI.
    #[inline]
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    /// Stores `frame` as the newest frame. Returns `true` if the slot was previously empty
    /// (meaning the caller should send a wakeup event to the UI task).
    ///
    /// If an unconsumed initial frame (`streaming_update == false`) is overwritten before
    /// the UI drains it, preserve `streaming_update = false` so the UI still resets/fits
    /// the viewport for the newly armed capture session.
    pub(crate) fn publish(&self, mut frame: StreamingFrame) -> bool {
        let old = {
            let mut guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_some_and(|prev| !prev.streaming_update) {
                frame.streaming_update = false;
            }
            let prev = guard.replace(frame);
            self.pending.store(true, Ordering::Release);
            prev
        };
        let was_empty = old.is_none();
        drop(old);
        was_empty
    }

    pub(crate) fn take(&self) -> Option<StreamingFrame> {
        let mut guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        let frame = guard.take();
        self.pending.store(false, Ordering::Release);
        frame
    }

    /// Discards any pending unconsumed frame and returns `true` if one was present.
    pub(crate) fn clear(&self) -> bool {
        let old = {
            let mut guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
            let prev = guard.take();
            self.pending.store(false, Ordering::Release);
            prev
        };
        let had = old.is_some();
        drop(old);
        had
    }
}

#[derive(Debug)]
pub(crate) enum DebuggerCommand {
    ArmCapture(ArmCaptureRequest),
    ForceTrigger,
    Stop,
}

#[derive(Debug)]
pub(crate) enum DebuggerEvent {
    Connected {
        info: CoreInfo,
        status: CoreStatus,
    },
    Status(CoreStatus),
    Telemetry(StreamTelemetry),
    /// Signals that [`StreamingFrameSlot`] holds a new pre-built oscilloscope waveform frame.
    StreamFrameReady,
    /// Emitted when a triggered capture finishes or when a live stream stops with final data.
    CaptureReady(StreamingFrame),
    Error(String),
    Closed,
}

fn chain_to_instruction(chain: u8) -> XilinxInstruction {
    match chain {
        1 => XilinxInstruction::User1,
        2 => XilinxInstruction::User2,
        3 => XilinxInstruction::User3,
        _ => XilinxInstruction::User4,
    }
}

fn open_transport(
    connections: &BoardConnectionsHandle,
    lease: &UsbChannelLease,
    mode: DebuggerTransportMode,
) -> Result<Box<dyn DebugTransport>, String> {
    let board = lease.board();
    match mode {
        DebuggerTransportMode::Jtag { tck_hz, chain } => {
            if board.family() != FpgaFamily::Artix7 {
                return Err(format!(
                    "{} does not support JTAG USERx tunneling.",
                    board.name()
                ));
            }
            let ftdi = connections.open_ftdi_in_session(lease)?;
            let jtag = XilinxJtag::init(ftdi, board).map_err(|e| e.to_string())?;
            let transport = JtagDebugTransport::new(jtag)
                .map_err(|e| e.to_string())?
                .with_tck_freq(f64::from(tck_hz.max(MIN_JTAG_TCK_HZ)))
                .map_err(|e| e.to_string())?
                .with_instruction(chain_to_instruction(chain));
            Ok(Box::new(transport))
        }
        DebuggerTransportMode::Spi => Err(format!(
            "SPI hardware debugger transport for {} is not yet implemented on the host.",
            board.name()
        )),
    }
}

fn resolve_signal_specs(info: &CoreInfo, req: &ArmCaptureRequest) -> Vec<HardwareSignalSpec> {
    if !req.signal_specs.is_empty() {
        return req.signal_specs.clone();
    }
    let probe_w = usize::from(info.probe_width).max(1);
    let mut specs = Vec::new();
    for bit in 0..probe_w {
        if !req.enable_mask.is_empty() && !req.enable_mask.get(bit).copied().unwrap_or(false) {
            continue;
        }
        let name = format!("probe[{bit}]");
        specs.push(HardwareSignalSpec {
            name: name.clone(),
            full_path: name,
            lsb: bit,
            width: 1,
            signed: false,
            default_radix: ValueRadix::Binary,
        });
    }
    specs
}

pub(crate) fn build_waveform_from_decoded(
    specs: &[HardwareSignalSpec],
    period_ps: u64,
    capture: &DecodedCapture,
) -> Arc<LoadedWaveform> {
    let period = period_ps.max(1);
    let sample_slices: Vec<(u64, &[u32])> = capture
        .samples
        .iter()
        .map(|s| (s.cycle, s.words.as_slice()))
        .collect();
    let trigger_cycle = capture
        .trigger_index
        .and_then(|idx| capture.samples.get(idx).map(|s| s.cycle));
    let mut wave = LoadedWaveform::from_hardware_capture(
        specs,
        &sample_slices,
        period,
        trigger_cycle,
        Vec::new(),
    );
    wave.overflow_gaps = hardware_overflow_gap(wave.duration_ps, period, capture.dropped_cycles);
    Arc::new(wave)
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected panic".to_owned()
    }
}

fn run_worker_guarded(
    body: impl FnOnce() -> Result<(), String>,
    events: &async_channel::Sender<DebuggerEvent>,
) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _ = events.send_blocking(DebuggerEvent::Error(error));
        }
        Err(payload) => {
            let msg = panic_payload_message(payload);
            let _ = events.send_blocking(DebuggerEvent::Error(format!(
                "Debugger worker panicked: {msg}"
            )));
        }
    }
    let _ = events.send_blocking(DebuggerEvent::Closed);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn debugger_worker(
    connections: BoardConnectionsHandle,
    board: Board,
    index: usize,
    mode: DebuggerTransportMode,
    stop: Arc<AtomicBool>,
    frame_slot: Arc<StreamingFrameSlot>,
    commands: async_channel::Receiver<DebuggerCommand>,
    events: async_channel::Sender<DebuggerEvent>,
) {
    run_worker_guarded(
        || {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let lease = connections.acquire_channel_lease(board, index, UsbChannel::Jtag)?;
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let transport = open_transport(&connections, &lease, mode)?;
            let mut client = DebugClient::new(transport);
            run_client_loop(
                &mut client,
                mode.theoretical_payload_bytes_per_sec(),
                &stop,
                &frame_slot,
                &commands,
                &events,
            )
        },
        &events,
    );
}

struct ActiveCapture {
    req: ArmCaptureRequest,
    signal_specs: Vec<HardwareSignalSpec>,
    stream_decoder: Option<StreamingCaptureDecoder>,
    waveform_builder: Option<StreamingWaveformBuilder>,
    pending_delta: Vec<DecodedSample>,
    bandwidth: StreamBandwidthTracker,
    last_emit: Instant,
    last_telemetry_emit: Instant,
    last_dropped_poll: Instant,
    first_emit_pending: bool,
    emitted_any: bool,
    dirty: bool,
    overflow_seen: bool,
    dropped_cycles: u32,
}

impl ActiveCapture {
    fn drain_decoder_into_builder(&mut self) {
        let (Some(decoder), Some(builder)) =
            (self.stream_decoder.as_mut(), self.waveform_builder.as_mut())
        else {
            return;
        };
        self.pending_delta.clear();
        let latest_cycle = decoder.drain_incremental(&mut self.pending_delta);
        for sample in &self.pending_delta {
            builder.push_sample(sample.cycle, &sample.words);
        }
        if let Some(end_c) = latest_cycle {
            builder.advance_to_cycle(end_c);
        }
    }

    fn build_streaming_snapshot(
        &mut self,
        dropped_cycles: u32,
    ) -> Option<(Arc<LoadedWaveform>, u64)> {
        let (Some(decoder), Some(builder)) =
            (self.stream_decoder.as_ref(), self.waveform_builder.as_mut())
        else {
            return None;
        };
        let (partial_samples, partial_end) = decoder.peek_partial_page();
        if !builder.has_samples() && partial_samples.is_empty() {
            return None;
        }
        let partial_slices: Vec<(u64, &[u32])> = partial_samples
            .iter()
            .map(|s| (s.cycle, s.words.as_slice()))
            .collect();
        let period = self.req.clock_period_ps.max(1);
        let mut wave = builder.snapshot(&partial_slices, partial_end, Vec::new());
        if wave.groups.is_empty() {
            return None;
        }
        wave.overflow_gaps = hardware_overflow_gap(wave.duration_ps, period, dropped_cycles);
        let captured_samples = builder.cycle_span().max(
            wave.duration_ps
                .saturating_sub(wave.start_time_ps)
                .div_ceil(period),
        );
        Some((Arc::new(wave), captured_samples))
    }
}

pub(crate) fn run_client_loop<T: DebugTransport>(
    client: &mut DebugClient<T>,
    theoretical_max_bps: f64,
    stop: &AtomicBool,
    frame_slot: &StreamingFrameSlot,
    commands: &async_channel::Receiver<DebuggerCommand>,
    events: &async_channel::Sender<DebuggerEvent>,
) -> Result<(), String> {
    let info = client.discover().map_err(|e| e.to_string())?;
    let initial_status = client.read_status().map_err(|e| e.to_string())?;
    let _ = events.send_blocking(DebuggerEvent::Connected {
        info: info.clone(),
        status: initial_status,
    });

    let mut active: Option<ActiveCapture> = None;

    while !stop.load(Ordering::Relaxed) && !commands.is_closed() && !events.is_closed() {
        let mut handled_command = false;
        while let Ok(cmd) = commands.try_recv() {
            handled_command = true;
            match cmd {
                DebuggerCommand::ArmCapture(req) => {
                    frame_slot.clear();
                    let signal_specs = resolve_signal_specs(&info, &req);
                    let (stream_decoder, waveform_builder) = if req.stream_mode {
                        let use_rle = req.rle_enabled
                            && (info.has_cap(CAP_WORD_RLE) || info.has_cap(CAP_BITSTREAM_RLE));
                        match StreamingCaptureDecoder::new(
                            &info,
                            &req.enable_mask,
                            use_rle,
                            DEFAULT_MAX_SPARSE_TRANSITIONS,
                        ) {
                            Ok(dec) => {
                                let builder = StreamingWaveformBuilder::new(
                                    signal_specs.clone(),
                                    req.clock_period_ps.max(1),
                                    DEFAULT_MAX_SPARSE_TRANSITIONS,
                                );
                                (Some(dec), Some(builder))
                            }
                            Err(err) => {
                                let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                                active = None;
                                continue;
                            }
                        }
                    } else {
                        (None, None)
                    };
                    if let Err(err) = program_and_arm(client, &info, &req) {
                        let _ = events.send_blocking(DebuggerEvent::Error(err));
                        active = None;
                    } else {
                        let now = Instant::now();
                        let mut bandwidth = StreamBandwidthTracker::new(theoretical_max_bps, now);
                        if let Ok(status) = client.read_status() {
                            let _ = events.send_blocking(DebuggerEvent::Status(status));
                        }
                        if req.stream_mode {
                            let _ = events.send_blocking(DebuggerEvent::Telemetry(
                                bandwidth.snapshot(now, true, 0, false),
                            ));
                        }
                        active = Some(ActiveCapture {
                            req,
                            signal_specs,
                            stream_decoder,
                            waveform_builder,
                            pending_delta: Vec::with_capacity(1024),
                            bandwidth,
                            last_emit: now,
                            last_telemetry_emit: now,
                            last_dropped_poll: now,
                            first_emit_pending: true,
                            emitted_any: false,
                            dirty: false,
                            overflow_seen: false,
                            dropped_cycles: 0,
                        });
                    }
                }
                DebuggerCommand::ForceTrigger => {
                    if let Err(err) = client.force_trigger() {
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                    }
                }
                DebuggerCommand::Stop => {
                    let prev_active = active.take();
                    let pre_stop_status =
                        if prev_active.as_ref().is_some_and(|cap| cap.req.stream_mode) {
                            client.read_status().ok()
                        } else {
                            None
                        };
                    if let Err(err) = client.stop() {
                        active = prev_active;
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                    } else {
                        let discarded_frame = frame_slot.take();
                        let idle_status = client.read_status().ok();
                        let mut emitted_capture = false;
                        if let Some(mut cap) = prev_active
                            && cap.req.stream_mode
                        {
                            let now = Instant::now();
                            cap.drain_decoder_into_builder();
                            let committed_cycles = cap
                                .stream_decoder
                                .as_ref()
                                .map_or(0, StreamingCaptureDecoder::committed_cycles);
                            let mut final_status = idle_status
                                .clone()
                                .unwrap_or_else(|| CoreStatus::idle(committed_cycles));
                            if let Some(pre) = pre_stop_status {
                                final_status.sample_count =
                                    final_status.sample_count.max(pre.sample_count);
                                final_status.dropped_cycles =
                                    final_status.dropped_cycles.max(pre.dropped_cycles);
                                final_status.overflow_seen |= pre.overflow_seen;
                            }
                            final_status.dropped_cycles =
                                final_status.dropped_cycles.max(cap.dropped_cycles);
                            final_status.overflow_seen |= cap.overflow_seen;
                            let telemetry = cap.bandwidth.snapshot(
                                now,
                                false,
                                final_status.dropped_cycles,
                                false,
                            );

                            let has_data = cap
                                .stream_decoder
                                .as_ref()
                                .is_some_and(StreamingCaptureDecoder::has_samples)
                                || cap
                                    .waveform_builder
                                    .as_ref()
                                    .is_some_and(StreamingWaveformBuilder::has_samples);

                            if (cap.dirty
                                || discarded_frame.is_some()
                                || final_status.dropped_cycles > 0)
                                && has_data
                                && let Some((waveform, captured_samples)) =
                                    cap.build_streaming_snapshot(final_status.dropped_cycles)
                            {
                                let _ = events.send_blocking(DebuggerEvent::CaptureReady(
                                    StreamingFrame {
                                        status: final_status.clone(),
                                        waveform,
                                        cycle_mode: cap.req.cycle_mode,
                                        captured_samples,
                                        dropped_cycles: final_status.dropped_cycles,
                                        telemetry: Some(telemetry),
                                        streaming_update: cap.emitted_any
                                            && discarded_frame
                                                .as_ref()
                                                .is_none_or(|frame| frame.streaming_update),
                                    },
                                ));
                                emitted_capture = true;
                            }
                            if !emitted_capture {
                                let _ = events.send_blocking(DebuggerEvent::Telemetry(telemetry));
                            }
                        }
                        if !emitted_capture && let Some(status) = idle_status {
                            let _ = events.send_blocking(DebuggerEvent::Status(status));
                        }
                    }
                }
            }
        }

        if let Some(cap) = active.as_mut() {
            if cap.req.stream_mode {
                let poll_start = Instant::now();
                match client.poll_stream_burst(STREAM_POLL_FRAMES) {
                    Ok(burst) => {
                        let now = Instant::now();
                        let word_count = burst.words.len();
                        let continuous_poll = word_count >= SLOTS_PER_FRAME;
                        let live_state = CaptureState::from(burst.last_flags & 0x07);
                        cap.overflow_seen |= burst.any_overflow;
                        let just_overflowed =
                            cap.bandwidth
                                .record_burst(&burst, poll_start, now, continuous_poll);

                        if cap.overflow_seen
                            && (just_overflowed
                                || cap.last_dropped_poll.elapsed() >= DROPPED_CYCLES_POLL_INTERVAL)
                        {
                            if let Ok(dropped) = client.read_dropped_cycles() {
                                if dropped > cap.dropped_cycles {
                                    cap.dirty = true;
                                }
                                cap.dropped_cycles = cap.dropped_cycles.max(dropped);
                            }
                            cap.last_dropped_poll = now;
                        }

                        if word_count > 0
                            && let Some(decoder) = cap.stream_decoder.as_mut()
                        {
                            decoder.push_words(&burst.words);
                            cap.drain_decoder_into_builder();
                            cap.dirty = true;
                        }

                        let has_samples = cap
                            .stream_decoder
                            .as_ref()
                            .is_some_and(StreamingCaptureDecoder::has_samples)
                            || cap
                                .waveform_builder
                                .as_ref()
                                .is_some_and(StreamingWaveformBuilder::has_samples);

                        let frame_interval_ready = cap.first_emit_pending
                            || cap.last_emit.elapsed() >= STREAM_UI_UPDATE_INTERVAL;

                        let mut frame_emitted = false;
                        if (cap.dirty || just_overflowed)
                            && has_samples
                            && frame_interval_ready
                            && !frame_slot.is_pending()
                        {
                            cap.first_emit_pending = false;
                            cap.last_emit = now;
                            // Derive live status directly from the micro-frame flags instead
                            // of issuing 6 blocking `read_reg` JTAG round-trips mid-stream.
                            let committed_cycles = cap
                                .stream_decoder
                                .as_ref()
                                .map_or(0, StreamingCaptureDecoder::committed_cycles);
                            let status = CoreStatus::streaming_snapshot(
                                match live_state {
                                    CaptureState::Idle | CaptureState::Unknown(_) => {
                                        CaptureState::Streaming
                                    }
                                    other => other,
                                },
                                cap.overflow_seen,
                                committed_cycles,
                                cap.dropped_cycles,
                            );
                            if let Some((waveform, captured_samples)) =
                                cap.build_streaming_snapshot(cap.dropped_cycles)
                            {
                                let telemetry = cap.bandwidth.snapshot(
                                    now,
                                    true,
                                    cap.dropped_cycles,
                                    just_overflowed,
                                );
                                let is_continuation = cap.emitted_any;
                                let frame = StreamingFrame {
                                    status,
                                    waveform,
                                    cycle_mode: cap.req.cycle_mode,
                                    captured_samples,
                                    dropped_cycles: cap.dropped_cycles,
                                    telemetry: Some(telemetry),
                                    streaming_update: is_continuation,
                                };
                                let should_notify = frame_slot.publish(frame);
                                if should_notify
                                    && events
                                        .send_blocking(DebuggerEvent::StreamFrameReady)
                                        .is_err()
                                {
                                    break;
                                }
                                cap.emitted_any = true;
                                cap.dirty = false;
                                cap.last_telemetry_emit = now;
                                frame_emitted = true;
                            }
                        }

                        if !frame_emitted
                            && (cap.last_telemetry_emit.elapsed() >= STREAM_TELEMETRY_IDLE_INTERVAL
                                || just_overflowed)
                        {
                            let telemetry = cap.bandwidth.snapshot(
                                now,
                                true,
                                cap.dropped_cycles,
                                just_overflowed,
                            );
                            if events
                                .send_blocking(DebuggerEvent::Telemetry(telemetry))
                                .is_err()
                            {
                                break;
                            }
                            cap.last_telemetry_emit = now;
                        }

                        // Only yield briefly when the FPGA FIFO returned fewer than one
                        // full micro-frame of words; keep draining back-to-back while busy.
                        if !continuous_poll {
                            thread::sleep(STREAM_IDLE_POLL_SLEEP);
                        }
                    }
                    Err(err) => {
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                        active = None;
                    }
                }
            } else {
                match client.read_status() {
                    Ok(status) => {
                        let done = status.state == CaptureState::Done;
                        let _ = events.send_blocking(DebuggerEvent::Status(status));
                        if done {
                            let req = cap.req.clone();
                            let specs = cap.signal_specs.clone();
                            active = None;
                            match client.drain_capture(&info) {
                                Ok((final_status, raw_words)) => {
                                    match decode_capture(&info, &req, &final_status, &raw_words) {
                                        Ok(capture) => {
                                            let waveform = build_waveform_from_decoded(
                                                &specs,
                                                req.clock_period_ps,
                                                &capture,
                                            );
                                            let _ = events.send_blocking(
                                                DebuggerEvent::CaptureReady(StreamingFrame {
                                                    status: final_status,
                                                    waveform,
                                                    cycle_mode: req.cycle_mode,
                                                    captured_samples: capture
                                                        .captured_cycle_count(),
                                                    dropped_cycles: capture.dropped_cycles,
                                                    telemetry: None,
                                                    streaming_update: false,
                                                }),
                                            );
                                        }
                                        Err(err) => {
                                            let _ = events.send_blocking(DebuggerEvent::Error(err));
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ =
                                        events.send_blocking(DebuggerEvent::Error(err.to_string()));
                                }
                            }
                        } else {
                            thread::sleep(TRIGGER_POLL_INTERVAL);
                        }
                    }
                    Err(err) => {
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                        active = None;
                    }
                }
            }
        } else if !handled_command {
            thread::sleep(Duration::from_millis(20));
        }
    }

    let _ = client.stop();
    Ok(())
}

fn program_and_arm<T: DebugTransport>(
    client: &mut DebugClient<T>,
    info: &CoreInfo,
    req: &ArmCaptureRequest,
) -> Result<(), String> {
    let probe_w = usize::from(info.probe_width).max(1);
    let mut rules = req.trigger_rules.clone();
    rules.resize(probe_w, TriggerRule::DontCare);
    let mut mask = req.enable_mask.clone();
    mask.resize(probe_w, false);

    let use_rle =
        req.rle_enabled && (info.has_cap(CAP_WORD_RLE) || info.has_cap(CAP_BITSTREAM_RLE));

    if info.profile == DebugProfile::Full || info.has_cap(CAP_BIT_EXACT) {
        let capture_w = usize::from(info.capture_width).max(1);
        let term1 = vec![TriggerRule::DontCare; probe_w];
        let qual = vec![TriggerRule::DontCare; probe_w];
        let combine_mode = 0u8;
        client
            .configure_full_capture(
                &rules,
                &term1,
                &qual,
                &mask,
                capture_w,
                combine_mode,
                req.delta_enabled && use_rle,
                req.post_trigger_words,
                req.holdoff_count,
                req.decim_div,
            )
            .map_err(|e| e.to_string())?;
        client
            .arm_with_options(req.stream_mode, use_rle, !use_rle)
            .map_err(|e| e.to_string())
    } else if info.profile == DebugProfile::Balanced
        || (info.has_cap(CAP_COMPACTOR) && info.has_cap(CAP_POW2_PACK))
    {
        client
            .configure_balanced_capture(
                &rules,
                &mask,
                req.post_trigger_words,
                req.holdoff_count,
                req.decim_div,
            )
            .map_err(|e| e.to_string())?;
        client
            .arm_with_options(req.stream_mode, use_rle, false)
            .map_err(|e| e.to_string())
    } else {
        client
            .configure_basic_capture(
                &rules,
                req.post_trigger_words,
                req.holdoff_count,
                req.decim_div,
            )
            .map_err(|e| e.to_string())?;
        client
            .arm_with_options(req.stream_mode, false, false)
            .map_err(|e| e.to_string())
    }
}

fn decode_capture(
    info: &CoreInfo,
    req: &ArmCaptureRequest,
    status: &CoreStatus,
    raw_words: &[u32],
) -> Result<DecodedCapture, String> {
    let probe_w = usize::from(info.probe_width).max(1);
    let mut mask = req.enable_mask.clone();
    mask.resize(probe_w, false);

    let use_rle =
        req.rle_enabled && (info.has_cap(CAP_WORD_RLE) || info.has_cap(CAP_BITSTREAM_RLE));

    if info.profile == DebugProfile::Full || info.has_cap(CAP_BIT_EXACT) {
        if use_rle && info.page_words > 0 {
            decode_full_paged_bitstream_sparse(
                probe_w,
                usize::from(info.ram_width),
                usize::from(info.page_words),
                &mask,
                raw_words,
                status,
            )
            .map_err(|e| e.to_string())
        } else {
            let entries = if req.stream_mode {
                (raw_words.len() * 32) / usize::from(info.ram_width).max(1)
            } else if status.wrapped {
                usize::from(info.ram_depth)
            } else {
                usize::from(status.write_ptr)
            };
            let ram_w = usize::from(info.ram_width).max(1);
            let total_valid_bits = if entries == 0 {
                0
            } else if !req.stream_mode && status.last_fill > 0 {
                ((entries - 1) * ram_w + usize::from(status.last_fill)).min(raw_words.len() * 32)
            } else {
                (entries * ram_w).min(raw_words.len() * 32)
            };
            decode_full_raw_bitstream_sparse(probe_w, &mask, total_valid_bits, raw_words, status)
                .map_err(|e| e.to_string())
        }
    } else if info.profile == DebugProfile::Balanced
        || (info.has_cap(CAP_COMPACTOR) && info.has_cap(CAP_POW2_PACK))
    {
        decode_balanced_stream_sparse(probe_w, &mask, raw_words, status).map_err(|e| e.to_string())
    } else {
        decode_simple_raw_sparse(probe_w, raw_words, status).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    use alchitry_interface::debugger::{
        CAP_COMPACTOR, CAP_POW2_PACK, CAP_STREAMING, CAP_WORD_RLE, DEFAULT_DEBUG_TCK_HZ,
        DebugClient, DebugTransport, MAGIC_VER, MicroFrame, PROFILE_BALANCED, PROFILE_SIMPLE,
        REG_CAPS, REG_CTRL, REG_DROPPED_TOTAL, REG_GEOMETRY, REG_MAGIC_VER, REG_RAM_INFO,
        REG_SAMPLE_CNT_HI, REG_SAMPLE_CNT_LO, REG_STATUS, SLOTS_PER_FRAME, StreamBurst,
        TriggerRule,
    };
    use alchitry_waveform::{BitState, HardwareSignalSpec, SignalValueKind, ValueRadix};

    use super::{
        ArmCaptureRequest, DROP_HOLD_DURATION, DebuggerCommand, DebuggerEvent,
        DebuggerTransportMode, StreamBandwidthTracker, StreamingFrameSlot, format_bandwidth_bps,
        run_client_loop, run_worker_guarded,
    };

    struct MockStreamingTransport {
        profile: u8,
        caps: u32,
        running: bool,
        stream_words: VecDeque<u32>,
        total_cycles: u64,
        dropped_total: u32,
        frame_flags: u8,
        reg_reads_while_streaming: usize,
    }

    impl MockStreamingTransport {
        fn new(words: Vec<u32>, total_cycles: u64) -> Self {
            Self {
                profile: PROFILE_BALANCED,
                caps: CAP_COMPACTOR | CAP_POW2_PACK | CAP_WORD_RLE | CAP_STREAMING,
                running: false,
                stream_words: words.into(),
                total_cycles,
                dropped_total: 0,
                frame_flags: 4, // CaptureState::Streaming, overflow=0
                reg_reads_while_streaming: 0,
            }
        }

        fn simple(words: Vec<u32>, total_cycles: u64) -> Self {
            Self {
                profile: PROFILE_SIMPLE,
                caps: CAP_STREAMING,
                ..Self::new(words, total_cycles)
            }
        }
    }

    impl DebugTransport for MockStreamingTransport {
        fn status(&mut self) -> alchitry_interface::Result<u8> {
            Ok(0x0A)
        }
        fn flush_stream(&mut self) -> alchitry_interface::Result<()> {
            Ok(())
        }
        fn read_reg(&mut self, addr: u8) -> alchitry_interface::Result<u32> {
            if self.running {
                self.reg_reads_while_streaming += 1;
            }
            let val = match addr {
                REG_MAGIC_VER => MAGIC_VER,
                REG_GEOMETRY => (u32::from(self.profile) << 24) | (16 << 12) | 16,
                REG_RAM_INFO => (24 << 24) | (256 << 8),
                REG_CAPS => self.caps,
                REG_STATUS => {
                    if self.running {
                        4 | if self.dropped_total > 0 { 0x10 } else { 0 }
                    } else {
                        0
                    }
                }
                REG_SAMPLE_CNT_LO => self.total_cycles as u32,
                REG_SAMPLE_CNT_HI => (self.total_cycles >> 32) as u32,
                REG_DROPPED_TOTAL => self.dropped_total,
                _ => 0,
            };
            Ok(val)
        }
        fn write_reg(&mut self, addr: u8, value: u32) -> alchitry_interface::Result<()> {
            if addr == REG_CTRL {
                if (value & 0x04) != 0 {
                    self.running = false;
                } else if (value & 0x01) != 0 {
                    self.running = true;
                }
            }
            Ok(())
        }
        fn shift_config(&mut self, _bytes: &[u8]) -> alchitry_interface::Result<()> {
            Ok(())
        }
        fn read_stream_frames(
            &mut self,
            frame_count: usize,
        ) -> alchitry_interface::Result<Vec<MicroFrame>> {
            let mut frames = Vec::new();
            for seq in 0..frame_count {
                let mut words = Vec::new();
                let mut mask = 0u16;
                for slot in 0..SLOTS_PER_FRAME {
                    if let Some(w) = self.stream_words.pop_front() {
                        words.push(w);
                        mask |= 1u16 << slot;
                    }
                }
                if !words.is_empty() {
                    frames.push(MicroFrame {
                        words,
                        valid_mask: mask,
                        flags: self.frame_flags,
                        seq: (seq as u8) & 0x0F,
                    });
                }
            }
            Ok(frames)
        }
    }

    #[test]
    fn streaming_worker_builds_waveform_off_thread_with_rle_and_overflow_telemetry() {
        // 1 initial word + 124,999,999 repeated packed words (8 lanes/word = 1,000,000,000 cycles = 10s @ 100 MHz).
        let mut words = vec![0x0000_FFFF];
        words.push(0x8000_0000 | 124_999_999);
        let mut transport = MockStreamingTransport::new(words, 1_000_000_000);
        // Bit 3 = overflow_seen, bits 2:0 = 4 (Streaming).
        transport.frame_flags = 0x08 | 0x04;
        transport.dropped_total = 42;
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_slot = Arc::new(StreamingFrameSlot::default());
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let theoretical = DebuggerTransportMode::Jtag {
            tck_hz: DEFAULT_DEBUG_TCK_HZ as u32,
            chain: 4,
        }
        .theoretical_payload_bytes_per_sec();

        let worker_stop = stop.clone();
        let worker_slot = frame_slot.clone();
        let handle = thread::spawn(move || {
            run_client_loop(
                &mut client,
                theoretical,
                &worker_stop,
                &worker_slot,
                &cmd_rx,
                &evt_tx,
            )
            .unwrap();
            client.into_inner().reg_reads_while_streaming
        });

        let connected = evt_rx.recv_blocking().expect("Connected event");
        assert!(matches!(connected, DebuggerEvent::Connected { .. }));

        let mut mask = vec![false; 16];
        mask[0] = true;
        mask[1] = true;
        cmd_tx
            .send_blocking(DebuggerCommand::ArmCapture(ArmCaptureRequest {
                enable_mask: mask,
                trigger_rules: vec![TriggerRule::DontCare; 16],
                post_trigger_words: 128,
                holdoff_count: 0,
                decim_div: 0,
                rle_enabled: true,
                delta_enabled: false,
                stream_mode: true,
                signal_specs: vec![
                    HardwareSignalSpec {
                        name: "a".to_owned(),
                        full_path: "top.a".to_owned(),
                        lsb: 0,
                        width: 1,
                        signed: false,
                        default_radix: ValueRadix::Binary,
                    },
                    HardwareSignalSpec {
                        name: "b".to_owned(),
                        full_path: "top.b".to_owned(),
                        lsb: 1,
                        width: 1,
                        signed: false,
                        default_radix: ValueRadix::Binary,
                    },
                ],
                clock_period_ps: 10_000,
                cycle_mode: false,
            }))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got_frame = None;
        while Instant::now() < deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                if matches!(ev, DebuggerEvent::StreamFrameReady)
                    && let Some(frame) = frame_slot.take()
                {
                    got_frame = Some(frame);
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
        let frame = got_frame.expect("expected pre-built streaming frame in mailbox");
        let telem = frame.telemetry.expect("streaming telemetry");
        assert!(
            frame.status.overflow_seen && telem.overflow_seen,
            "overflow flag must propagate from micro-frame flags into status and telemetry"
        );
        // B16: exact REG_DROPPED_TOTAL is polled on overflow edge and reported live mid-stream.
        assert_eq!(frame.dropped_cycles, 42);
        assert_eq!(frame.status.dropped_cycles, 42);
        assert_eq!(telem.dropped_cycles, 42);
        assert!(telem.dropping_now);
        assert_eq!(frame.waveform.overflow_gaps.len(), 1);
        assert_eq!(frame.waveform.overflow_gaps[0].dropped_cycles, 42);
        assert_eq!(frame.captured_samples, 1_000_000_000);
        assert_eq!(frame.waveform.duration_ps, 10_000_000_000_000);
        assert_eq!(
            frame.waveform.groups[0].signals[0].value_at(0),
            Some(SignalValueKind::Bit(BitState::One))
        );
        assert_eq!(
            frame.waveform.groups[0].signals[1].value_at(0),
            Some(SignalValueKind::Bit(BitState::One))
        );

        cmd_tx.send_blocking(DebuggerCommand::Stop).unwrap();
        let stop_deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_dropped_on_stop = false;
        while Instant::now() < stop_deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                match ev {
                    DebuggerEvent::CaptureReady(final_frame) => {
                        assert_eq!(final_frame.dropped_cycles, 42);
                        assert_eq!(final_frame.telemetry.map(|t| t.dropped_cycles), Some(42));
                        saw_dropped_on_stop = true;
                        break;
                    }
                    DebuggerEvent::Telemetry(t) if !t.streaming && t.dropped_cycles == 42 => {
                        saw_dropped_on_stop = true;
                        break;
                    }
                    _ => {}
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(
            saw_dropped_on_stop,
            "Stop must report exact REG_DROPPED_TOTAL count"
        );

        stop.store(true, Ordering::Relaxed);
        let reg_reads = handle.join().unwrap();
        assert!(
            reg_reads <= 14,
            "live streaming should only issue low-rate REG_DROPPED_TOTAL reads after overflow (got {reg_reads} reg reads)"
        );
    }

    #[test]
    fn stop_emits_idle_status_when_partial_stream_snapshot_is_empty() {
        // Balanced stream containing only an orphan RLE_LONG (no DATA word yet -> empty snapshot).
        let transport = MockStreamingTransport::new(vec![0x8000_0010], 0);
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_slot = Arc::new(StreamingFrameSlot::default());
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let worker_stop = stop.clone();
        let worker_slot = frame_slot.clone();
        let handle = thread::spawn(move || {
            run_client_loop(
                &mut client,
                1_750_000.0,
                &worker_stop,
                &worker_slot,
                &cmd_rx,
                &evt_tx,
            )
            .unwrap();
        });

        let connected = evt_rx.recv_blocking().expect("Connected event");
        assert!(matches!(connected, DebuggerEvent::Connected { .. }));

        let mut mask = vec![false; 16];
        mask[0] = true;
        cmd_tx
            .send_blocking(DebuggerCommand::ArmCapture(ArmCaptureRequest {
                enable_mask: mask,
                trigger_rules: vec![TriggerRule::DontCare; 16],
                post_trigger_words: 128,
                holdoff_count: 0,
                decim_div: 0,
                rle_enabled: true,
                delta_enabled: false,
                stream_mode: true,
                signal_specs: Vec::new(),
                clock_period_ps: 10_000,
                cycle_mode: false,
            }))
            .unwrap();
        thread::sleep(Duration::from_millis(25));
        cmd_tx.send_blocking(DebuggerCommand::Stop).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_idle = false;
        while Instant::now() < deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                if let DebuggerEvent::Status(st) = ev
                    && st.state == alchitry_interface::debugger::CaptureState::Idle
                {
                    saw_idle = true;
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            saw_idle,
            "Stop must emit Status(Idle) when no capture samples can be flushed"
        );

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn bandwidth_tracker_computes_utilization_saturation_drops_and_idle_decay() {
        let t0 = Instant::now();
        let theoretical = DebuggerTransportMode::Jtag {
            tck_hz: DEFAULT_DEBUG_TCK_HZ as u32,
            chain: 4,
        }
        .theoretical_payload_bytes_per_sec();
        assert!(
            (1_700_000.0..=1_800_000.0).contains(&theoretical),
            "15 MHz JTAG theoretical payload ceiling should be ~1.76 MB/s (got {theoretical})"
        );

        let mut tracker = StreamBandwidthTracker::new(theoretical, t0);

        // Simulate 100 ms of 50% full bursts (each 2.5 ms, 472/945 valid slots).
        // B20: verify burst start-to-end windowing avoids fencepost rate bias.
        let mut now = t0;
        let burst_dt = Duration::from_micros(2_500);
        for _ in 0..40 {
            let start = now;
            now += burst_dt;
            let burst = StreamBurst {
                words: Vec::new(),
                frames_requested: 63,
                frames_received: 63,
                valid_slots: 472,
                total_slots: 945,
                last_flags: 0x04,
                any_overflow: false,
                seq_gaps: 0,
            };
            tracker.record_burst(&burst, start, now, true);
        }
        let mid = tracker.snapshot(now, true, 0, false);
        assert!(
            (0.45..=0.55).contains(&mid.utilization),
            "50% slot occupancy should read ~50% utilization (got {})",
            mid.utilization
        );
        // 40 * 472 * 4 bytes / 0.100 s = 755,200 B/s (exact without fencepost error).
        assert!(
            (mid.bytes_per_sec - 755_200.0).abs() < 100.0,
            "window bytes/sec should match exact burst start-to-end duration (got {})",
            mid.bytes_per_sec
        );
        assert!(!mid.has_drops());
        assert!(!mid.has_link_errors());

        // B17: intra-burst sequence gaps are link integrity errors, NOT FIFO drops / dropping_now.
        let gap_start = now;
        now += burst_dt;
        let gap_burst = StreamBurst {
            words: Vec::new(),
            frames_requested: 63,
            frames_received: 63,
            valid_slots: 200,
            total_slots: 945,
            last_flags: 0x04,
            any_overflow: false,
            seq_gaps: 2,
        };
        assert!(!tracker.record_burst(&gap_burst, gap_start, now, true));
        let gap_snap = tracker.snapshot(now, true, 0, false);
        assert!(gap_snap.has_link_errors());
        assert_eq!(gap_snap.seq_gaps, 2);
        assert!(!gap_snap.has_drops());
        assert!(!gap_snap.dropping_now);

        // Saturate with 100% full bursts + sticky overflow flag (flags[3] = 1).
        let mut overflow_edge = false;
        for _ in 0..160 {
            let start = now;
            now += burst_dt;
            let burst = StreamBurst {
                words: Vec::new(),
                frames_requested: 63,
                frames_received: 63,
                valid_slots: 945,
                total_slots: 945,
                last_flags: 0x0C,
                any_overflow: true,
                seq_gaps: 0,
            };
            overflow_edge |= tracker.record_burst(&burst, start, now, true);
        }
        assert!(overflow_edge);
        let sat = tracker.snapshot(now, true, 10, false);
        assert!(
            sat.utilization >= 0.95,
            "saturated bursts must reach ~100% utilization (got {})",
            sat.utilization
        );
        assert!(sat.overflow_seen);
        assert!(sat.has_drops());
        assert!(sat.dropping_now);

        // B6: Continue streaming past DROP_HOLD_DURATION with sticky `any_overflow == true`
        // (MicroFrame.flags[3] never clears until re-arm) while `dropped_cycles` stops growing.
        // `dropping_now` MUST clear once the hold window elapses even at high link utilization!
        for _ in 0..450 {
            let start = now;
            now += burst_dt;
            let burst = StreamBurst {
                words: Vec::new(),
                frames_requested: 63,
                frames_received: 63,
                valid_slots: 945,
                total_slots: 945,
                last_flags: 0x0C,
                any_overflow: true,
                seq_gaps: 0,
            };
            assert!(!tracker.record_burst(&burst, start, now, true));
        }
        let after_hold = tracker.snapshot(now, true, 10, false);
        assert!(after_hold.overflow_seen);
        assert!(
            !after_hold.dropping_now,
            "sticky overflow flag must not latch dropping_now forever when dropped_cycles is static"
        );

        // If REG_DROPPED_TOTAL increments again, `dropping_now` immediately re-arms for DROP_HOLD_DURATION.
        let new_drop = tracker.snapshot(now, true, 25, false);
        assert!(new_drop.dropping_now);
        assert_eq!(new_drop.dropped_cycles, 25);

        // Advance past both BANDWIDTH_WINDOW and DROP_HOLD_DURATION with no new data -> idle decay.
        now += DROP_HOLD_DURATION + Duration::from_millis(50);
        let idle = tracker.snapshot(now, true, 25, false);
        assert_eq!(idle.utilization, 0.0);
        assert_eq!(idle.bytes_per_sec, 0.0);
        assert!(idle.overflow_seen);
        assert!(!idle.dropping_now);

        assert_eq!(format_bandwidth_bps(0.0), "0 B/s");
        assert_eq!(format_bandwidth_bps(740_000.0), "740 KB/s");
        assert_eq!(format_bandwidth_bps(1_520_000.0), "1.52 MB/s");
    }

    #[test]
    fn streaming_worker_skips_snapshot_builds_while_frame_slot_is_occupied() {
        // B5: While `frame_slot` still holds an unconsumed frame, the worker must continue
        // draining JTAG words into the incremental builder WITHOUT building/overwriting
        // frames until the UI consumes the slot.
        let mut words = Vec::with_capacity(200);
        for i in 0..200u32 {
            words.push(0x0000_0001 | ((i & 0xFF) << 1));
        }
        let transport = MockStreamingTransport::new(words, 0);
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_slot = Arc::new(StreamingFrameSlot::default());
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let worker_stop = stop.clone();
        let worker_slot = frame_slot.clone();
        let handle = thread::spawn(move || {
            run_client_loop(
                &mut client,
                1_750_000.0,
                &worker_stop,
                &worker_slot,
                &cmd_rx,
                &evt_tx,
            )
            .unwrap();
        });

        let _ = evt_rx.recv_blocking().expect("Connected event");
        let mut mask = vec![false; 16];
        mask[0] = true;
        mask[1] = true;
        cmd_tx
            .send_blocking(DebuggerCommand::ArmCapture(ArmCaptureRequest {
                enable_mask: mask,
                trigger_rules: vec![TriggerRule::DontCare; 16],
                post_trigger_words: 128,
                holdoff_count: 0,
                decim_div: 0,
                rle_enabled: true,
                delta_enabled: false,
                stream_mode: true,
                signal_specs: vec![HardwareSignalSpec {
                    name: "a".to_owned(),
                    full_path: "top.a".to_owned(),
                    lsb: 0,
                    width: 1,
                    signed: false,
                    default_radix: ValueRadix::Binary,
                }],
                clock_period_ps: 10_000,
                cycle_mode: false,
            }))
            .unwrap();

        // Wait for the first frame to populate `frame_slot`, then leave it occupied.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !frame_slot.is_pending() {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(frame_slot.is_pending());

        // Capture the Arc pointer of the pending waveform; wait >30 ms (several 7 ms frame intervals)
        // and confirm the worker did NOT rebuild/replace the unconsumed frame while occupied.
        let initial_frame = frame_slot.take().expect("initial frame");
        let sentinel_ptr = Arc::as_ptr(&initial_frame.waveform) as usize;
        assert!(frame_slot.publish(initial_frame));
        assert!(frame_slot.is_pending());

        thread::sleep(Duration::from_millis(35));
        let still_same = frame_slot.take().expect("sentinel frame untouched");
        assert_eq!(
            Arc::as_ptr(&still_same.waveform) as usize,
            sentinel_ptr,
            "worker must not rebuild/overwrite StreamingFrameSlot while slot is occupied"
        );
        assert!(!frame_slot.is_pending());

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn streaming_worker_emits_telemetry_when_snapshot_has_no_signal_specs() {
        // B15: Simple profile with all-false enable_mask yields empty signal specs, so
        // `build_streaming_snapshot` returns `None`. Telemetry events must still be emitted
        // rather than starving behind an `else if`.
        let mut transport = MockStreamingTransport::simple(vec![0x1234, 0x5678], 2);
        transport.frame_flags = 0x08 | 0x04; // Streaming + overflow_seen
        transport.dropped_total = 7;
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_slot = Arc::new(StreamingFrameSlot::default());
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let worker_stop = stop.clone();
        let worker_slot = frame_slot.clone();
        let handle = thread::spawn(move || {
            run_client_loop(
                &mut client,
                1_750_000.0,
                &worker_stop,
                &worker_slot,
                &cmd_rx,
                &evt_tx,
            )
            .unwrap();
        });

        let _ = evt_rx.recv_blocking().expect("Connected event");
        cmd_tx
            .send_blocking(DebuggerCommand::ArmCapture(ArmCaptureRequest {
                enable_mask: vec![false; 16],
                trigger_rules: vec![TriggerRule::DontCare; 16],
                post_trigger_words: 128,
                holdoff_count: 0,
                decim_div: 0,
                rle_enabled: false,
                delta_enabled: false,
                stream_mode: true,
                signal_specs: Vec::new(),
                clock_period_ps: 10_000,
                cycle_mode: false,
            }))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_overflow_telemetry = false;
        while Instant::now() < deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                if let DebuggerEvent::Telemetry(t) = ev
                    && t.overflow_seen
                    && t.dropped_cycles == 7
                {
                    saw_overflow_telemetry = true;
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(
            saw_overflow_telemetry,
            "telemetry must still be emitted even when build_streaming_snapshot returns None"
        );

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn run_worker_guarded_converts_panic_into_error_and_closed_events() {
        // B19: A worker panic must never leave the UI stuck connected.
        let (evt_tx, evt_rx) = async_channel::unbounded();
        run_worker_guarded(|| panic!("simulated decoder panic"), &evt_tx);

        let first = evt_rx.recv_blocking().expect("error event");
        match first {
            DebuggerEvent::Error(msg) => {
                assert!(
                    msg.contains("simulated decoder panic"),
                    "panic payload should be surfaced in DebuggerEvent::Error (got {msg:?})"
                );
            }
            other => panic!("expected DebuggerEvent::Error, got {other:?}"),
        }
        let second = evt_rx.recv_blocking().expect("closed event");
        assert!(matches!(second, DebuggerEvent::Closed));
    }

    #[test]
    fn stop_flushes_unconsumed_streaming_frame_when_dropped_cycles_is_zero() {
        // Balanced stream with 1 DATA word (0x0003) and 0 dropped cycles.
        let transport = MockStreamingTransport::new(vec![0x0000_0003], 0);
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_slot = Arc::new(StreamingFrameSlot::default());
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let worker_stop = stop.clone();
        let worker_slot = frame_slot.clone();
        let handle = thread::spawn(move || {
            run_client_loop(
                &mut client,
                1_750_000.0,
                &worker_stop,
                &worker_slot,
                &cmd_rx,
                &evt_tx,
            )
            .unwrap();
        });

        let connected = evt_rx.recv_blocking().expect("Connected event");
        assert!(matches!(connected, DebuggerEvent::Connected { .. }));

        let mut mask = vec![false; 16];
        mask[0] = true;
        mask[1] = true;
        cmd_tx
            .send_blocking(DebuggerCommand::ArmCapture(ArmCaptureRequest {
                enable_mask: mask,
                trigger_rules: vec![TriggerRule::DontCare; 16],
                post_trigger_words: 128,
                holdoff_count: 0,
                decim_div: 0,
                rle_enabled: true,
                delta_enabled: false,
                stream_mode: true,
                signal_specs: vec![HardwareSignalSpec {
                    name: "a".to_owned(),
                    full_path: "top.a".to_owned(),
                    lsb: 0,
                    width: 1,
                    signed: false,
                    default_radix: ValueRadix::Binary,
                }],
                clock_period_ps: 10_000,
                cycle_mode: false,
            }))
            .unwrap();

        // Wait until the worker publishes a streaming frame into frame_slot, and
        // intentionally DO NOT consume it from frame_slot before sending Stop.
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_frame_ready = false;
        while Instant::now() < ready_deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                if matches!(ev, DebuggerEvent::StreamFrameReady) {
                    saw_frame_ready = true;
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
        assert!(saw_frame_ready, "expected StreamFrameReady before Stop");

        // Send Stop while frame_slot still holds the unconsumed frame and dropped_cycles == 0.
        cmd_tx.send_blocking(DebuggerCommand::Stop).unwrap();

        let stop_deadline = Instant::now() + Duration::from_secs(2);
        let mut flushed_capture = None;
        while Instant::now() < stop_deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                if let DebuggerEvent::CaptureReady(frame) = ev {
                    flushed_capture = Some((
                        frame.waveform,
                        frame.captured_samples,
                        frame.dropped_cycles,
                        frame.streaming_update,
                    ));
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(2));
            }
        }
        let (waveform, captured_samples, dropped_cycles, streaming_update) = flushed_capture
            .expect("Stop must emit CaptureReady when clearing an unconsumed streaming frame");
        assert!(captured_samples >= 1);
        assert_eq!(dropped_cycles, 0);
        assert!(
            !streaming_update,
            "flushing an unconsumed first frame should keep streaming_update = false so viewport fits"
        );
        assert_eq!(
            waveform.groups[0].signals[0].value_at(0),
            Some(SignalValueKind::Bit(BitState::One))
        );
        assert!(
            frame_slot.take().is_none(),
            "Stop must clear frame_slot after flushing CaptureReady"
        );

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn streaming_frame_slot_preserves_initial_frame_flag_when_coalescing() {
        use super::{CaptureState, CoreStatus, LoadedWaveform, StreamTelemetry, StreamingFrame};

        let slot = StreamingFrameSlot::default();
        let make_frame = |samples: u64, streaming_update: bool| StreamingFrame {
            status: CoreStatus::streaming_snapshot(CaptureState::Streaming, false, samples, 0),
            waveform: Arc::new(LoadedWaveform::from_groups(10_000, Vec::new())),
            cycle_mode: false,
            captured_samples: samples,
            dropped_cycles: 0,
            telemetry: Some(StreamTelemetry::default()),
            streaming_update,
        };

        assert!(!slot.is_pending());
        assert!(slot.publish(make_frame(10, false)));
        assert!(slot.is_pending());
        assert!(!slot.publish(make_frame(20, true)));
        assert!(slot.is_pending());

        let drained = slot.take().expect("coalesced frame");
        assert!(!slot.is_pending());
        assert_eq!(drained.captured_samples, 20);
        assert!(
            !drained.streaming_update,
            "overwriting an unconsumed initial frame must preserve streaming_update = false"
        );

        // Once the initial frame has been consumed, subsequent updates remain streaming_update = true.
        assert!(slot.publish(make_frame(30, true)));
        assert!(slot.is_pending());
        let next = slot.take().expect("subsequent frame");
        assert!(!slot.is_pending());
        assert_eq!(next.captured_samples, 30);
        assert!(next.streaming_update);
    }
}
