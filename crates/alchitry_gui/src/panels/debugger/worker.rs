//! Background USB/JTAG/SPI worker for live Hardware Debugger sessions (Protocol v2).
//!
//! Performs all USB/JTAG I/O, stream decoding, cycle-exact overflow gap alignment,
//! incremental waveform construction, and link bandwidth / overflow telemetry
//! completely off the UI thread, publishing ready-to-render `Arc<LoadedWaveform>`
//! frames through a latest-slot mailbox at up to 144 Hz oscilloscope cadence.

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
        CaptureState, CoreInfo, CoreStatus, DEFAULT_MAX_SPARSE_TRANSITIONS, DebugClient,
        DebugTransport, DecodedCapture, DecodedOverflowGap, DecodedSample, JtagDebugTransport,
        MAX_JTAG_BURST_FRAMES, MICRO_FRAME_BYTES, SLOTS_PER_FRAME, StreamBurst,
        StreamingCaptureDecoder, TriggerRule, decode_capture_sparse,
    },
};
use alchitry_waveform::{
    HardwareSignalSpec, LoadedWaveform, OverflowGap, StreamingWaveformBuilder, ValueRadix,
    hardware_overflow_gap,
};

use crate::services::board_connections::{BoardConnectionsHandle, UsbChannel, UsbChannelLease};

/// Up to 63 JTAG micro-frames = 4,033 bytes (1 cmd + 4,032 payload), fitting inside
/// a single 4,080-byte FT2232H MPSSE burst (~2.3 ms at 15 MHz TCK, up to 945
/// 32-bit stream words per poll).
const STREAM_POLL_WORDS: usize = MAX_JTAG_BURST_FRAMES * SLOTS_PER_FRAME;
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
        let wire_bytes_per_burst = (1 + MAX_JTAG_BURST_FRAMES * MICRO_FRAME_BYTES) as f64;
        let payload_bytes_per_burst = (MAX_JTAG_BURST_FRAMES * SLOTS_PER_FRAME * 4) as f64;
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
    /// Active drop indicator held briefly after an overflow rising edge or drop counter increment.
    pub(crate) dropping_now: bool,
    /// Exact dropped cycle count from resolved gap records / `REG_DROPPED_TOTAL`.
    pub(crate) dropped_cycles: u64,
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
    last_dropped_cycles: u64,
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
        dropped_cycles: u64,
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
        // strictly from recent drop events (initial rising edge or drop count growth)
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
    pub(crate) dropped_cycles: u64,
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
    let first_cycle = capture.samples.iter().map(|s| s.cycle).min().unwrap_or(0);
    let exact_gaps: Vec<OverflowGap> = capture
        .overflow_gaps
        .iter()
        .filter_map(|g| {
            let start_ps = g
                .start_cycle
                .saturating_sub(first_cycle)
                .saturating_mul(period);
            let end_ps = g
                .end_cycle
                .saturating_sub(first_cycle)
                .saturating_mul(period);
            (end_ps > start_ps).then_some(OverflowGap {
                start_time_ps: start_ps,
                end_time_ps: end_ps,
                dropped_cycles: g.dropped_cycles,
            })
        })
        .collect();
    let has_exact_gaps = !exact_gaps.is_empty();
    let mut wave = LoadedWaveform::from_hardware_capture(
        specs,
        &sample_slices,
        period,
        trigger_cycle,
        exact_gaps,
    );
    if !has_exact_gaps && capture.dropped_cycles > 0 {
        wave.overflow_gaps =
            hardware_overflow_gap(wave.end_time_ps, period, capture.dropped_cycles);
    }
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
    pending_gaps: Vec<DecodedOverflowGap>,
    resolved_gaps: Vec<DecodedOverflowGap>,
    saw_exact_gap: bool,
    bandwidth: StreamBandwidthTracker,
    last_emit: Instant,
    last_telemetry_emit: Instant,
    last_dropped_poll: Instant,
    first_emit_pending: bool,
    emitted_any: bool,
    dirty: bool,
    overflow_seen: bool,
    dropped_cycles: u64,
    last_checkpoint_poll_cycles: u64,
}

impl ActiveCapture {
    fn drain_decoder_into_builder(&mut self) {
        let (Some(decoder), Some(builder)) =
            (self.stream_decoder.as_mut(), self.waveform_builder.as_mut())
        else {
            return;
        };
        self.pending_delta.clear();
        self.pending_gaps.clear();
        let latest_cycle = decoder.drain_incremental(&mut self.pending_delta);
        decoder.drain_incremental_gaps(&mut self.pending_gaps);

        // Interleave newly decoded samples and resolved overflow gaps in chronological
        // cycle order so unknown (`X`) spans are written before resumed samples.
        let mut si = 0usize;
        let mut gi = 0usize;
        while si < self.pending_delta.len() || gi < self.pending_gaps.len() {
            let take_sample = match (self.pending_delta.get(si), self.pending_gaps.get(gi)) {
                (Some(s), Some(g)) => s.cycle < g.start_cycle,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_sample {
                let sample = &self.pending_delta[si];
                builder.push_sample(sample.cycle, &sample.words);
                si += 1;
            } else {
                let gap = self.pending_gaps[gi];
                if gap.end_cycle > gap.start_cycle {
                    self.saw_exact_gap = true;
                }
                builder.push_unknown_gap(gap.start_cycle, gap.end_cycle);
                if let Some(last) = self.resolved_gaps.last_mut()
                    && last.end_cycle == gap.start_cycle
                {
                    last.end_cycle = gap.end_cycle;
                    last.dropped_cycles = last.dropped_cycles.saturating_add(gap.dropped_cycles);
                } else {
                    self.resolved_gaps.push(gap);
                }
                gi += 1;
            }
        }
        if let Some(end_c) = latest_cycle {
            builder.advance_to_cycle(end_c);
        }
        let resolved_total = decoder.resolved_dropped_cycles();
        if resolved_total > self.dropped_cycles {
            self.dropped_cycles = resolved_total;
        }
    }

    fn build_streaming_snapshot(
        &mut self,
        dropped_cycles: u64,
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
        let origin = builder.origin_cycle().unwrap_or(0);
        let exact_gaps: Vec<OverflowGap> = self
            .resolved_gaps
            .iter()
            .filter_map(|g| {
                let start_ps = g.start_cycle.saturating_sub(origin).saturating_mul(period);
                let end_ps = g.end_cycle.saturating_sub(origin).saturating_mul(period);
                (end_ps > start_ps).then_some(OverflowGap {
                    start_time_ps: start_ps,
                    end_time_ps: end_ps,
                    dropped_cycles: g.dropped_cycles,
                })
            })
            .collect();
        let has_exact_gaps = !exact_gaps.is_empty();
        let mut wave = builder.snapshot(&partial_slices, partial_end, exact_gaps);
        if wave.groups.is_empty() {
            return None;
        }
        if wave.start_time_ps > 0 && !self.resolved_gaps.is_empty() {
            let min_retained_cycle = origin.saturating_add(wave.start_time_ps / period);
            self.resolved_gaps
                .retain(|g| g.end_cycle > min_retained_cycle);
        }
        if !self.saw_exact_gap && !has_exact_gaps && dropped_cycles > 0 {
            wave.overflow_gaps = hardware_overflow_gap(wave.end_time_ps, period, dropped_cycles);
        }
        let captured_samples = builder
            .cycle_span()
            .max(wave.duration_ps().div_ceil(period));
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
                DebuggerCommand::ArmCapture(mut req) => {
                    frame_slot.clear();
                    req.stream_mode &= info.has_streaming();
                    let signal_specs = resolve_signal_specs(&info, &req);
                    let (stream_decoder, waveform_builder) = if req.stream_mode {
                        match StreamingCaptureDecoder::new(
                            &info,
                            &req.enable_mask,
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
                            pending_gaps: Vec::with_capacity(16),
                            resolved_gaps: Vec::new(),
                            saw_exact_gap: false,
                            bandwidth,
                            last_emit: now,
                            last_telemetry_emit: now,
                            last_dropped_poll: now,
                            first_emit_pending: true,
                            emitted_any: false,
                            dirty: false,
                            overflow_seen: false,
                            dropped_cycles: 0,
                            last_checkpoint_poll_cycles: 0,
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
                            if (cap.overflow_seen
                                || pre_stop_status.as_ref().is_some_and(|s| s.overflow_seen))
                                && let Some(decoder) = cap.stream_decoder.as_mut()
                            {
                                match client.drain_gap_events() {
                                    Ok((records, _)) => {
                                        if !records.is_empty() {
                                            decoder.push_gap_events(&records);
                                            cap.dirty = true;
                                        }
                                    }
                                    Err(err) => {
                                        let _ = events
                                            .send_blocking(DebuggerEvent::Error(err.to_string()));
                                    }
                                }
                            }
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
                            let total_dropped = cap
                                .dropped_cycles
                                .max(u64::from(final_status.dropped_cycles));
                            final_status.dropped_cycles =
                                total_dropped.min(u64::from(u32::MAX)) as u32;
                            final_status.overflow_seen |= cap.overflow_seen || total_dropped > 0;
                            let telemetry =
                                cap.bandwidth.snapshot(now, false, total_dropped, false);

                            let has_data = cap
                                .stream_decoder
                                .as_ref()
                                .is_some_and(StreamingCaptureDecoder::has_samples)
                                || cap
                                    .waveform_builder
                                    .as_ref()
                                    .is_some_and(StreamingWaveformBuilder::has_samples);

                            if (cap.dirty || discarded_frame.is_some() || total_dropped > 0)
                                && has_data
                                && let Some((waveform, captured_samples)) =
                                    cap.build_streaming_snapshot(total_dropped)
                            {
                                let _ = events.send_blocking(DebuggerEvent::CaptureReady(
                                    StreamingFrame {
                                        status: final_status.clone(),
                                        waveform,
                                        cycle_mode: cap.req.cycle_mode,
                                        captured_samples,
                                        dropped_cycles: total_dropped,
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
                match client.poll_stream_burst(STREAM_POLL_WORDS) {
                    Ok(burst) => {
                        let now = Instant::now();
                        let word_count = burst.words.len();
                        let continuous_poll = word_count >= SLOTS_PER_FRAME;
                        let live_state = CaptureState::from(burst.last_flags & 0x07);
                        let first_overflow = burst.any_overflow && !cap.overflow_seen;
                        cap.overflow_seen |= burst.any_overflow;
                        let just_overflowed =
                            cap.bandwidth
                                .record_burst(&burst, poll_start, now, continuous_poll);

                        // Drain hardware overflow gap records strictly BEFORE feeding newly
                        // received words so post-gap samples land at exact wall-clock cycles.
                        let mut gap_drain_err: Option<String> = None;
                        let mut drained_gap_records = false;
                        if let Some(decoder) = cap.stream_decoder.as_mut() {
                            let checkpoint_due = decoder
                                .committed_cycles()
                                .saturating_sub(cap.last_checkpoint_poll_cycles)
                                >= 2_000_000_000;
                            if (cap.overflow_seen && word_count > 0)
                                || first_overflow
                                || checkpoint_due
                            {
                                match client.drain_gap_events() {
                                    Ok((records, _)) => {
                                        if checkpoint_due {
                                            cap.last_checkpoint_poll_cycles =
                                                decoder.committed_cycles();
                                        }
                                        if !records.is_empty() {
                                            decoder.push_gap_events(&records);
                                            drained_gap_records = true;
                                            cap.dirty = true;
                                        }
                                    }
                                    Err(err) => {
                                        gap_drain_err = Some(err.to_string());
                                    }
                                }
                            }
                        }

                        if let Some(err) = gap_drain_err {
                            let _ = events.send_blocking(DebuggerEvent::Error(err));
                            active = None;
                            continue;
                        }

                        if cap.overflow_seen
                            && (just_overflowed
                                || cap.last_dropped_poll.elapsed() >= DROPPED_CYCLES_POLL_INTERVAL)
                        {
                            if let Ok(dropped) = client.read_dropped_cycles() {
                                let dropped_u64 = u64::from(dropped);
                                if dropped_u64 > cap.dropped_cycles {
                                    cap.dirty = true;
                                }
                                cap.dropped_cycles = cap.dropped_cycles.max(dropped_u64);
                            }
                            cap.last_dropped_poll = now;
                        }

                        if word_count > 0
                            && let Some(decoder) = cap.stream_decoder.as_mut()
                        {
                            decoder.push_words(&burst.words);
                            cap.dirty = true;
                        }
                        if word_count > 0 || drained_gap_records {
                            cap.drain_decoder_into_builder();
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
                                cap.dropped_cycles.min(u64::from(u32::MAX)) as u32,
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
    let trig_w = usize::from(info.trigger_width);
    let mut rules = req.trigger_rules.clone();
    rules.resize(trig_w, TriggerRule::DontCare);
    let mut mask = req.enable_mask.clone();
    mask.resize(probe_w, false);

    let holdoff = if info.has_holdoff() && info.trigger_width > 0 {
        req.holdoff_count
    } else {
        0
    };
    let decim = if info.has_decimation() {
        req.decim_div
    } else {
        0
    };
    client
        .configure_capture(info, &rules, &mask, req.post_trigger_words, holdoff, decim)
        .map_err(|e| e.to_string())?;
    let use_rle = req.rle_enabled && info.has_rle();
    let stream_mode = req.stream_mode && info.has_streaming();
    client
        .arm_with_options(stream_mode, use_rle)
        .map_err(|e| e.to_string())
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
    decode_capture_sparse(info, &mask, raw_words, status).map_err(|e| e.to_string())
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
        CAP_FLEX_POW2, CAP_INLINE_TRIG, CAP_PRETRIGGER, CAP_RLE_WORD, CAP_STREAMING,
        DEFAULT_DEBUG_TCK_HZ, DebugClient, DebugTransport, MAGIC_VER, REG_CAPS, REG_CTRL,
        REG_DECIM_CFG, REG_DROPPED_TOTAL, REG_GAP_DELTA, REG_GAP_INFO, REG_GAP_LEN, REG_GEOMETRY,
        REG_MAGIC_VER, REG_RAM_INFO, REG_SAMPLE_CNT_HI, REG_SAMPLE_CNT_LO, REG_STATUS,
        REG_TRIG_CFG, RawGapRecord, StreamBurst, TriggerRule,
    };
    use alchitry_waveform::{
        BitState, HardwareSignalSpec, OverflowGap, SignalValueKind, ValueRadix,
    };

    use super::{
        ArmCaptureRequest, DROP_HOLD_DURATION, DebuggerCommand, DebuggerEvent,
        DebuggerTransportMode, StreamBandwidthTracker, StreamingFrameSlot, format_bandwidth_bps,
        program_and_arm, run_client_loop, run_worker_guarded,
    };

    struct MockStreamingTransport {
        running: bool,
        stream_words: VecDeque<u32>,
        gap_records: VecDeque<RawGapRecord>,
        total_cycles: u64,
        dropped_total: u32,
        frame_flags: u8,
        reg_reads_while_streaming: usize,
        fail_gap_reads: bool,
        probe_width: u16,
        capture_width: u16,
        trigger_width: u16,
        caps: u32,
        reg_writes: Vec<(u8, u32)>,
        cfg_shifts: Vec<Vec<u8>>,
    }

    impl MockStreamingTransport {
        fn new(words: Vec<u32>, total_cycles: u64) -> Self {
            Self {
                running: false,
                stream_words: words.into(),
                gap_records: VecDeque::new(),
                total_cycles,
                dropped_total: 0,
                frame_flags: 4, // CaptureState::Streaming, overflow=0
                reg_reads_while_streaming: 0,
                fail_gap_reads: false,
                probe_width: 16,
                capture_width: 16,
                trigger_width: 16,
                caps: CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_INLINE_TRIG | CAP_STREAMING,
                reg_writes: Vec::new(),
                cfg_shifts: Vec::new(),
            }
        }

        fn simple(words: Vec<u32>, total_cycles: u64) -> Self {
            Self {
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
            if self.fail_gap_reads && matches!(addr, REG_GAP_INFO | REG_GAP_DELTA | REG_GAP_LEN) {
                return Err(alchitry_interface::InterfaceError::Io(
                    std::io::Error::other("simulated gap read error"),
                ));
            }
            let val = match addr {
                REG_MAGIC_VER => MAGIC_VER,
                REG_GEOMETRY => {
                    (u32::from(self.trigger_width) << 20)
                        | (u32::from(self.probe_width) << 10)
                        | u32::from(self.capture_width)
                }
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
                REG_GAP_INFO => {
                    let count = self.gap_records.len() as u32;
                    let valid = if count > 0 { 1u32 << 16 } else { 0 };
                    count | valid
                }
                REG_GAP_DELTA => self.gap_records.front().map_or(0, |r| r.accepted_delta),
                REG_GAP_LEN => self.gap_records.pop_front().map_or(0, |r| r.dropped_cycles),
                _ => 0,
            };
            Ok(val)
        }
        fn write_reg(&mut self, addr: u8, value: u32) -> alchitry_interface::Result<()> {
            self.reg_writes.push((addr, value));
            if addr == REG_CTRL {
                if (value & 0x04) != 0 {
                    self.running = false;
                } else if (value & 0x01) != 0 {
                    self.running = true;
                }
            }
            Ok(())
        }
        fn shift_config(&mut self, bytes: &[u8]) -> alchitry_interface::Result<()> {
            self.cfg_shifts.push(bytes.to_vec());
            Ok(())
        }
        fn read_stream_words(
            &mut self,
            max_words: usize,
        ) -> alchitry_interface::Result<(Vec<u32>, u8)> {
            let mut words = Vec::with_capacity(max_words.min(self.stream_words.len()));
            for _ in 0..max_words {
                if let Some(w) = self.stream_words.pop_front() {
                    words.push(w);
                } else {
                    break;
                }
            }
            Ok((words, self.frame_flags))
        }
    }

    #[test]
    fn streaming_worker_builds_waveform_off_thread_with_rle_and_overflow_telemetry() {
        // 1 initial word + 124,999,999 repeated packed words (8 lanes/word = 1,000,000,000 cycles = 10s @ 100 MHz).
        let words = vec![0x0000_FFFF, 0x8000_0000 | 124_999_999];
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
        // Exact REG_DROPPED_TOTAL is polled on overflow edge and reported live mid-stream.
        assert_eq!(frame.dropped_cycles, 42);
        assert_eq!(frame.status.dropped_cycles, 42);
        assert_eq!(telem.dropped_cycles, 42);
        assert!(telem.dropping_now);
        assert_eq!(frame.waveform.overflow_gaps.len(), 1);
        assert_eq!(frame.waveform.overflow_gaps[0].dropped_cycles, 42);
        assert_eq!(frame.captured_samples, 1_000_000_000);
        assert_eq!(frame.waveform.end_time_ps, 10_000_000_000_000);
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
            "live streaming should only issue low-rate gap/dropped reads after overflow (got {reg_reads} reg reads)"
        );
    }

    #[test]
    fn streaming_worker_drains_gap_queue_and_aligns_resumed_samples() {
        // 8 lanes/word (k=2 into CW=16):
        //   Word 0 = 0xFFFF (8 samples of 0b11 at cycles 0..7)
        //   Gap at decoded sample 8: 250 dropped cycles -> [8..258)
        //   Word 1 = 0x0000 (8 samples of 0b00 at cycles 258..265)
        let mut transport = MockStreamingTransport::new(vec![0x0000_FFFF, 0x0000_0000], 266);
        transport.frame_flags = 0x08 | 0x04;
        transport.gap_records.push_back(RawGapRecord {
            accepted_delta: 8,
            dropped_cycles: 250,
        });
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

        assert!(matches!(
            evt_rx.recv_blocking().expect("Connected"),
            DebuggerEvent::Connected { .. }
        ));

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

        let frame = got_frame.expect("expected streaming frame with aligned gap");
        assert_eq!(
            frame.waveform.overflow_gaps,
            vec![OverflowGap {
                start_time_ps: 80_000,
                end_time_ps: 2_580_000,
                dropped_cycles: 250,
            }]
        );
        assert_eq!(frame.dropped_cycles, 250);
        assert_eq!(frame.captured_samples, 266);
        assert_eq!(frame.waveform.end_time_ps, 2_660_000);
        let sig_a = &frame.waveform.groups[0].signals[0];
        assert_eq!(sig_a.value_at(0), Some(SignalValueKind::Bit(BitState::One)));
        assert_eq!(
            sig_a.value_at(80_000),
            Some(SignalValueKind::Bit(BitState::X))
        );
        assert_eq!(
            sig_a.value_at(2_570_000),
            Some(SignalValueKind::Bit(BitState::X))
        );
        assert_eq!(
            sig_a.value_at(2_580_000),
            Some(SignalValueKind::Bit(BitState::Zero))
        );

        cmd_tx.send_blocking(DebuggerCommand::Stop).unwrap();
        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn streaming_worker_aborts_and_emits_error_when_gap_drain_fails() {
        let mut transport = MockStreamingTransport::new(vec![0x0000_FFFF, 0x0000_0000], 266);
        transport.frame_flags = 0x08 | 0x04;
        transport.fail_gap_reads = true;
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

        assert!(matches!(
            evt_rx.recv_blocking().expect("Connected"),
            DebuggerEvent::Connected { .. }
        ));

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
                stream_mode: true,
                signal_specs: Vec::new(),
                clock_period_ps: 10_000,
                cycle_mode: false,
            }))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got_error = None;
        let mut got_capture = false;
        while Instant::now() < deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                match ev {
                    DebuggerEvent::Error(msg) => {
                        got_error = Some(msg);
                        break;
                    }
                    DebuggerEvent::StreamFrameReady | DebuggerEvent::CaptureReady(_) => {
                        got_capture = true;
                    }
                    _ => {}
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(
            !got_capture && !frame_slot.is_pending(),
            "worker must not emit misaligned streaming frame when gap drain fails"
        );
        let err = got_error.expect("expected DebuggerEvent::Error on gap drain failure");
        assert!(
            err.contains("simulated gap read error"),
            "unexpected error message: {err}"
        );

        stop.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn stop_emits_idle_status_when_partial_stream_snapshot_is_empty() {
        // Word-RLE stream containing only an orphan RLE_LONG (no DATA word yet -> empty snapshot).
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
        // Verify burst start-to-end windowing avoids fencepost rate bias.
        let mut now = t0;
        let burst_dt = Duration::from_micros(2_500);
        for _ in 0..40 {
            let start = now;
            now += burst_dt;
            let burst = StreamBurst {
                words: Vec::new(),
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

        // Intra-burst sequence gaps are link integrity errors, NOT FIFO drops / dropping_now.
        let gap_start = now;
        now += burst_dt;
        let gap_burst = StreamBurst {
            words: Vec::new(),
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

        // Continue streaming past DROP_HOLD_DURATION with sticky `any_overflow == true`
        // (MicroFrame.flags[3] never clears until re-arm) while `dropped_cycles` stops growing.
        // `dropping_now` MUST clear once the hold window elapses even at high link utilization!
        for _ in 0..450 {
            let start = now;
            now += burst_dt;
            let burst = StreamBurst {
                words: Vec::new(),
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

        // If dropped_cycles increments again, `dropping_now` immediately re-arms for DROP_HOLD_DURATION.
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
        // While `frame_slot` still holds an unconsumed frame, the worker must continue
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
        // Fixed (no-compactor) core with all-false enable_mask yields empty signal specs, so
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
        // A worker panic must never leave the UI stuck connected.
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
        // Word-RLE stream with 1 DATA word (0x0003) and 0 dropped cycles.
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

    #[test]
    fn program_and_arm_handles_partial_and_zero_trigger_widths_and_clamps_disabled_caps() {
        // 1. Partial trigger subset (TW=6 on PW=16 Pow2 core, no streaming/decim/holdoff/RLE).
        let mut t_partial = MockStreamingTransport::new(Vec::new(), 0);
        t_partial.trigger_width = 6;
        t_partial.caps = CAP_PRETRIGGER | CAP_FLEX_POW2;
        let mut client = DebugClient::new(t_partial);
        let info = client.discover().expect("discover partial-trigger core");
        assert_eq!(info.probe_width, 16);
        assert_eq!(info.trigger_width, 6);

        let req_partial = ArmCaptureRequest {
            enable_mask: vec![true; 16],
            trigger_rules: vec![TriggerRule::High; 6],
            post_trigger_words: 64,
            holdoff_count: 15,
            decim_div: 9,
            rle_enabled: true,
            stream_mode: true,
            signal_specs: Vec::new(),
            clock_period_ps: 10_000,
            cycle_mode: false,
        };
        program_and_arm(&mut client, &info, &req_partial)
            .expect("partial-trigger program_and_arm must succeed");
        let t_partial = client.into_inner();
        assert_eq!(t_partial.cfg_shifts.len(), 1);
        // ceil(3*6/8) = 3 trigger bytes + 7 16-bit compactor bytes = 10 bytes.
        assert_eq!(t_partial.cfg_shifts[0].len(), 10);
        assert!(
            !t_partial
                .reg_writes
                .iter()
                .any(|(addr, _)| *addr == REG_DECIM_CFG),
            "must not write REG_DECIM_CFG when decimation is unsupported"
        );
        let trig_cfg = t_partial
            .reg_writes
            .iter()
            .rev()
            .find(|(addr, _)| *addr == REG_TRIG_CFG)
            .map(|(_, v)| *v)
            .expect("REG_TRIG_CFG written");
        assert_eq!(
            trig_cfg, 64,
            "holdoff bits [31:16] must stay 0 when unsupported"
        );
        let arm_ctrl = t_partial
            .reg_writes
            .iter()
            .rev()
            .find(|(addr, v)| *addr == REG_CTRL && (*v & 0x01) != 0)
            .map(|(_, v)| *v)
            .expect("ARM write to REG_CTRL");
        assert_eq!(
            arm_ctrl, 0x01,
            "STREAM_MODE and RLE_ENABLE must be clamped off when unsupported"
        );

        // 2. Zero trigger bits (TW=0) on fixed (no compactor) core: must skip shift_config entirely.
        let mut t_zero_fixed = MockStreamingTransport::new(Vec::new(), 0);
        t_zero_fixed.trigger_width = 0;
        t_zero_fixed.caps = CAP_PRETRIGGER;
        let mut client = DebugClient::new(t_zero_fixed);
        let info = client.discover().expect("discover zero-trigger fixed core");
        assert_eq!(info.trigger_width, 0);
        let req_zero = ArmCaptureRequest {
            enable_mask: vec![true; 16],
            trigger_rules: Vec::new(),
            post_trigger_words: 32,
            holdoff_count: 5,
            decim_div: 0,
            rle_enabled: false,
            stream_mode: false,
            signal_specs: Vec::new(),
            clock_period_ps: 10_000,
            cycle_mode: false,
        };
        program_and_arm(&mut client, &info, &req_zero)
            .expect("zero-trigger fixed program_and_arm must succeed");
        let t_zero_fixed = client.into_inner();
        assert!(
            t_zero_fixed.cfg_shifts.is_empty(),
            "shift_config must be skipped when TW == 0 and no compactor exists"
        );

        // 3. Zero trigger bits (TW=0) on Pow2 core: must shift compactor-only bytes (7 bytes for 16b).
        let mut t_zero_pow2 = MockStreamingTransport::new(Vec::new(), 0);
        t_zero_pow2.trigger_width = 0;
        t_zero_pow2.caps = CAP_PRETRIGGER | CAP_FLEX_POW2;
        let mut client = DebugClient::new(t_zero_pow2);
        let info = client.discover().expect("discover zero-trigger Pow2 core");
        program_and_arm(&mut client, &info, &req_zero)
            .expect("zero-trigger Pow2 program_and_arm must succeed");
        let t_zero_pow2 = client.into_inner();
        assert_eq!(t_zero_pow2.cfg_shifts.len(), 1);
        assert_eq!(t_zero_pow2.cfg_shifts[0].len(), 7);
    }

    #[test]
    fn build_streaming_snapshot_does_not_resurrect_evicted_exact_gap_as_trailing_fallback() {
        use alchitry_interface::debugger::{CoreInfo, PROTOCOL_VERSION, StreamingCaptureDecoder};
        use alchitry_waveform::StreamingWaveformBuilder;

        use super::ActiveCapture;

        let info = CoreInfo {
            protocol_version: PROTOCOL_VERSION,
            schema_hash: 0xDEAD,
            probe_width: 16,
            capture_width: 16,
            trigger_width: 16,
            ram_width: 24,
            ram_depth: 256,
            page_words: 0,
            capabilities: CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_INLINE_TRIG | CAP_STREAMING,
        };
        let mut mask = vec![false; 16];
        mask[0] = true;
        mask[1] = true;

        let specs = vec![HardwareSignalSpec {
            name: "a".to_owned(),
            full_path: "top.a".to_owned(),
            lsb: 0,
            width: 1,
            signed: false,
            default_radix: ValueRadix::Binary,
        }];
        let now = Instant::now();
        let req = ArmCaptureRequest {
            enable_mask: mask.clone(),
            trigger_rules: vec![TriggerRule::DontCare; 16],
            post_trigger_words: 128,
            holdoff_count: 0,
            decim_div: 0,
            rle_enabled: true,
            stream_mode: true,
            signal_specs: specs.clone(),
            clock_period_ps: 10_000,
            cycle_mode: false,
        };
        let decoder = StreamingCaptureDecoder::new(&info, &mask, 8_192).unwrap();
        // Keep only 1 frozen TransitionBlock (1024 transitions) so pushing ~2,200 alternating
        // samples evicts the initial block containing the [8..258) gap.
        let builder = StreamingWaveformBuilder::new(specs.clone(), 10_000, 1024);

        let mut cap = ActiveCapture {
            req,
            signal_specs: specs,
            stream_decoder: Some(decoder),
            waveform_builder: Some(builder),
            pending_delta: Vec::new(),
            pending_gaps: Vec::new(),
            resolved_gaps: Vec::new(),
            saw_exact_gap: false,
            bandwidth: StreamBandwidthTracker::new(1_750_000.0, now),
            last_emit: now,
            last_telemetry_emit: now,
            last_dropped_poll: now,
            first_emit_pending: false,
            emitted_any: true,
            dirty: true,
            overflow_seen: true,
            dropped_cycles: 0,
            last_checkpoint_poll_cycles: 0,
        };

        // 1. Push initial word (8 samples), exact 250-cycle gap [8..258), and resumed word.
        {
            let dec = cap.stream_decoder.as_mut().unwrap();
            dec.push_gap_events(&[RawGapRecord {
                accepted_delta: 8,
                dropped_cycles: 250,
            }]);
            dec.push_words(&[0x0000_FFFF, 0x0000_0000]);
        }
        cap.drain_decoder_into_builder();
        assert!(cap.saw_exact_gap);
        assert_eq!(cap.dropped_cycles, 250);

        let (wave_before_eviction, _) = cap
            .build_streaming_snapshot(cap.dropped_cycles)
            .expect("snapshot before eviction");
        assert_eq!(
            wave_before_eviction.overflow_gaps,
            vec![OverflowGap {
                start_time_ps: 80_000,
                end_time_ps: 2_580_000,
                dropped_cycles: 250,
            }]
        );

        // 2. Push 300 words of alternating 2-bit lanes (0xCCCC -> 8 alternating transitions/word = 2,400 transitions)
        // so StreamingWaveformBuilder evicts the first frozen block and advances start_time_ps past 2_580_000 ps.
        {
            let dec = cap.stream_decoder.as_mut().unwrap();
            // 0xCCCC in 2-bit lanes: [0b00, 0b11, 0b00, 0b11, 0b00, 0b11, 0b00, 0b11] -> bit 0 toggles every cycle!
            let words = vec![0x0000_CCCCu32; 300];
            dec.push_words(&words);
        }
        cap.drain_decoder_into_builder();

        let (wave_after_eviction, _) = cap
            .build_streaming_snapshot(cap.dropped_cycles)
            .expect("snapshot immediately after eviction");
        assert!(
            wave_after_eviction.start_time_ps > 2_580_000,
            "expected rolling window eviction past the gap end (start_time_ps = {})",
            wave_after_eviction.start_time_ps
        );
        assert!(
            wave_after_eviction.overflow_gaps.is_empty(),
            "evicted gap must be pruned from wave.overflow_gaps"
        );
        assert!(
            cap.resolved_gaps.is_empty(),
            "evicted gap must be pruned from ActiveCapture.resolved_gaps"
        );

        // 3. Subsequent snapshot (and Stop) with session-cumulative dropped_cycles == 250
        // MUST NOT fabricate a phantom trailing fallback gap at the live leading edge.
        let (wave_next, _) = cap
            .build_streaming_snapshot(cap.dropped_cycles)
            .expect("subsequent snapshot after eviction");
        assert!(
            wave_next.overflow_gaps.is_empty(),
            "evicted exact gap must not resurrect as a phantom trailing fallback band"
        );
        assert_eq!(cap.dropped_cycles, 250);
    }
}
