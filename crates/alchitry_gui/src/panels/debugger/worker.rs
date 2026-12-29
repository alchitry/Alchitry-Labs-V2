//! Background USB/JTAG/SPI worker for live Hardware Debugger sessions.

use std::{
    sync::{
        Arc,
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
        DebugTransport, DecodedCapture, JtagDebugTransport, SLOTS_PER_FRAME,
        StreamingCaptureDecoder, TriggerRule, UartDebugTransport, decode_balanced_stream_sparse,
        decode_full_paged_bitstream_sparse, decode_full_raw_bitstream_sparse,
        decode_simple_raw_sparse,
    },
};

use crate::services::board_connections::{BoardConnectionsHandle, UsbChannel, UsbChannelLease};

/// 63 micro-frames = 4,033 bytes (1 cmd + 4,032 payload), fitting inside a
/// single 4,080-byte FT2232H MPSSE burst (~2.3 ms at 15 MHz TCK, up to 945
/// 32-bit stream words per poll).
const STREAM_POLL_FRAMES: usize = 63;
const STREAM_UI_UPDATE_INTERVAL: Duration = Duration::from_millis(120);
const STREAM_IDLE_POLL_SLEEP: Duration = Duration::from_millis(2);
const TRIGGER_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DebuggerTransportMode {
    Jtag {
        tck_hz: u32,
        chain: u8,
    },
    Spi,
    #[allow(dead_code)]
    Uart {
        baud: u32,
    },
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
    CaptureComplete {
        status: CoreStatus,
        capture: DecodedCapture,
        streaming_update: bool,
    },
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
                .with_tck_freq(f64::from(tck_hz.max(100_000)))
                .map_err(|e| e.to_string())?
                .with_instruction(chain_to_instruction(chain));
            Ok(Box::new(transport))
        }
        DebuggerTransportMode::Spi => Err(format!(
            "SPI hardware debugger transport for {} is not yet implemented on the host.",
            board.name()
        )),
        DebuggerTransportMode::Uart { baud } => {
            let serial = connections.open_serial_in_session(lease)?;
            let transport =
                UartDebugTransport::new(serial, baud.max(9600)).map_err(|e| e.to_string())?;
            Ok(Box::new(transport))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn debugger_worker(
    connections: BoardConnectionsHandle,
    board: Board,
    index: usize,
    mode: DebuggerTransportMode,
    stop: Arc<AtomicBool>,
    streaming_frame_pending: Arc<AtomicBool>,
    commands: async_channel::Receiver<DebuggerCommand>,
    events: async_channel::Sender<DebuggerEvent>,
) {
    let result = (|| -> Result<(), String> {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let channel = match mode {
            DebuggerTransportMode::Uart { .. } => UsbChannel::Serial,
            DebuggerTransportMode::Jtag { .. } | DebuggerTransportMode::Spi => UsbChannel::Jtag,
        };
        let lease = connections.acquire_channel_lease(board, index, channel)?;
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let transport = open_transport(&connections, &lease, mode)?;
        let mut client = DebugClient::new(transport);
        run_client_loop(
            &mut client,
            &stop,
            &streaming_frame_pending,
            &commands,
            &events,
        )
    })();
    if let Err(error) = result {
        let _ = events.send_blocking(DebuggerEvent::Error(error));
    }
    let _ = events.send_blocking(DebuggerEvent::Closed);
}

struct ActiveCapture {
    req: ArmCaptureRequest,
    stream_decoder: Option<StreamingCaptureDecoder>,
    last_emit: Instant,
    emitted_any: bool,
    dirty: bool,
    overflow_seen: bool,
}

pub(crate) fn run_client_loop<T: DebugTransport>(
    client: &mut DebugClient<T>,
    stop: &AtomicBool,
    streaming_frame_pending: &AtomicBool,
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
                    let stream_decoder = if req.stream_mode {
                        let use_rle = req.rle_enabled
                            && (info.has_cap(CAP_WORD_RLE) || info.has_cap(CAP_BITSTREAM_RLE));
                        match StreamingCaptureDecoder::new(
                            &info,
                            &req.enable_mask,
                            use_rle,
                            DEFAULT_MAX_SPARSE_TRANSITIONS,
                        ) {
                            Ok(dec) => Some(dec),
                            Err(err) => {
                                let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                                active = None;
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    if let Err(err) = program_and_arm(client, &info, &req) {
                        let _ = events.send_blocking(DebuggerEvent::Error(err));
                        active = None;
                    } else {
                        if let Ok(status) = client.read_status() {
                            let _ = events.send_blocking(DebuggerEvent::Status(status));
                        }
                        active = Some(ActiveCapture {
                            req,
                            stream_decoder,
                            last_emit: Instant::now(),
                            emitted_any: false,
                            dirty: false,
                            overflow_seen: false,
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
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                    } else {
                        let idle_status = client.read_status().ok();
                        let mut emitted_capture = false;
                        if let Some(cap) = prev_active
                            && cap.req.stream_mode
                            && let Some(decoder) = cap.stream_decoder
                            && cap.dirty
                            && decoder.has_samples()
                        {
                            let mut final_status = idle_status.clone().unwrap_or(CoreStatus {
                                state: CaptureState::Idle,
                                wrapped: false,
                                overflow_seen: false,
                                fifo_avail_words: 0,
                                write_ptr: 0,
                                last_fill: 0,
                                sample_count: decoder.committed_cycles(),
                                trigger_pos: 0,
                                dropped_cycles: 0,
                            });
                            if let Some(pre) = pre_stop_status {
                                final_status.sample_count =
                                    final_status.sample_count.max(pre.sample_count);
                                final_status.dropped_cycles =
                                    final_status.dropped_cycles.max(pre.dropped_cycles);
                                final_status.overflow_seen |= pre.overflow_seen;
                            }
                            let decoded = decoder.snapshot(&final_status);
                            if !decoded.samples.is_empty() {
                                let _ = events.send_blocking(DebuggerEvent::CaptureComplete {
                                    status: final_status,
                                    capture: decoded,
                                    streaming_update: cap.emitted_any,
                                });
                                emitted_capture = true;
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
                match client.poll_stream(STREAM_POLL_FRAMES) {
                    Ok((words, flags)) => {
                        let word_count = words.len();
                        let live_state = CaptureState::from(flags & 0x07);
                        let frame_overflow = ((flags >> 3) & 1) != 0;
                        cap.overflow_seen |= frame_overflow;

                        if let Some(decoder) = cap.stream_decoder.as_mut() {
                            if word_count > 0 {
                                decoder.push_words(&words);
                                cap.dirty = true;
                            }
                            let interval_ready = !cap.emitted_any
                                || cap.last_emit.elapsed() >= STREAM_UI_UPDATE_INTERVAL;
                            if cap.dirty
                                && decoder.has_samples()
                                && interval_ready
                                && !streaming_frame_pending.load(Ordering::Acquire)
                            {
                                // Derive live status directly from the micro-frame flags instead
                                // of issuing 6 blocking `read_reg` JTAG round-trips mid-stream.
                                let status = CoreStatus {
                                    state: match live_state {
                                        CaptureState::Idle | CaptureState::Unknown(_) => {
                                            CaptureState::Streaming
                                        }
                                        other => other,
                                    },
                                    wrapped: false,
                                    overflow_seen: cap.overflow_seen,
                                    fifo_avail_words: 0,
                                    write_ptr: 0,
                                    last_fill: 0,
                                    sample_count: decoder.committed_cycles(),
                                    trigger_pos: 0,
                                    dropped_cycles: 0,
                                };
                                let decoded = decoder.snapshot(&status);
                                if !decoded.samples.is_empty() {
                                    let is_continuation = cap.emitted_any;
                                    streaming_frame_pending.store(true, Ordering::Release);
                                    if events
                                        .send_blocking(DebuggerEvent::CaptureComplete {
                                            status,
                                            capture: decoded,
                                            streaming_update: is_continuation,
                                        })
                                        .is_err()
                                    {
                                        streaming_frame_pending.store(false, Ordering::Release);
                                        break;
                                    }
                                    cap.emitted_any = true;
                                    cap.dirty = false;
                                    cap.last_emit = Instant::now();
                                }
                            }
                        }
                        // Only yield briefly when the FPGA FIFO returned fewer than one
                        // full micro-frame of words; keep draining back-to-back while busy.
                        if word_count < SLOTS_PER_FRAME {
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
                            active = None;
                            match client.drain_capture(&info) {
                                Ok((final_status, raw_words)) => {
                                    match decode_capture(&info, &req, &final_status, &raw_words) {
                                        Ok(capture) => {
                                            let _ = events.send_blocking(
                                                DebuggerEvent::CaptureComplete {
                                                    status: final_status,
                                                    capture,
                                                    streaming_update: false,
                                                },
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
        CAP_COMPACTOR, CAP_POW2_PACK, CAP_STREAMING, CAP_WORD_RLE, DebugClient, DebugTransport,
        MAGIC_VER, MicroFrame, PROFILE_BALANCED, REG_CAPS, REG_CTRL, REG_GEOMETRY, REG_MAGIC_VER,
        REG_RAM_INFO, REG_SAMPLE_CNT_HI, REG_SAMPLE_CNT_LO, REG_STATUS, SLOTS_PER_FRAME,
        TriggerRule,
    };

    use super::{ArmCaptureRequest, DebuggerCommand, DebuggerEvent, run_client_loop};

    struct MockStreamingTransport {
        running: bool,
        stream_words: VecDeque<u32>,
        total_cycles: u64,
        frame_flags: u8,
        reg_reads_while_streaming: usize,
    }

    impl MockStreamingTransport {
        fn new(words: Vec<u32>, total_cycles: u64) -> Self {
            Self {
                running: false,
                stream_words: words.into(),
                total_cycles,
                frame_flags: 4, // CaptureState::Streaming, overflow=0
                reg_reads_while_streaming: 0,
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
            let caps = CAP_COMPACTOR | CAP_POW2_PACK | CAP_WORD_RLE | CAP_STREAMING;
            let val = match addr {
                REG_MAGIC_VER => MAGIC_VER,
                REG_GEOMETRY => (u32::from(PROFILE_BALANCED) << 24) | (16 << 12) | 16,
                REG_RAM_INFO => (24 << 24) | (256 << 8),
                REG_CAPS => caps,
                REG_STATUS => {
                    if self.running {
                        4 // CaptureState::Streaming
                    } else {
                        0 // CaptureState::Idle
                    }
                }
                REG_SAMPLE_CNT_LO => self.total_cycles as u32,
                REG_SAMPLE_CNT_HI => (self.total_cycles >> 32) as u32,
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
    fn streaming_worker_handles_10s_unchanging_rle_and_backpressure_without_flooding() {
        // 1 initial word + 124,999,999 repeated packed words (8 lanes/word = 1,000,000,000 cycles = 10s @ 100 MHz).
        let mut words = vec![0x0000_FFFF];
        words.push(0x8000_0000 | 124_999_999);
        let mut transport = MockStreamingTransport::new(words, 1_000_000_000);
        // Bit 3 = overflow_seen, bits 2:0 = 4 (Streaming).
        transport.frame_flags = 0x08 | 0x04;
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_pending = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let worker_stop = stop.clone();
        let worker_pending = frame_pending.clone();
        let handle = thread::spawn(move || {
            run_client_loop(&mut client, &worker_stop, &worker_pending, &cmd_rx, &evt_tx).unwrap();
            client.into_inner().reg_reads_while_streaming
        });

        // Wait for Connected event.
        let connected = evt_rx.recv_blocking().expect("Connected event");
        assert!(matches!(connected, DebuggerEvent::Connected { .. }));

        // Arm streaming capture with 2 active bits and RLE enabled.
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
            }))
            .unwrap();

        // Receive initial CaptureComplete event spanning the full 10 seconds in 2 sparse samples.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got_capture = None;
        let mut got_overflow = false;
        while Instant::now() < deadline {
            if let Ok(ev) = evt_rx.try_recv() {
                if let DebuggerEvent::CaptureComplete {
                    status, capture, ..
                } = ev
                {
                    frame_pending.store(false, Ordering::Release);
                    got_overflow = status.overflow_seen;
                    got_capture = Some(capture);
                    break;
                }
            } else {
                thread::sleep(Duration::from_millis(5));
            }
        }
        let capture = got_capture.expect("expected streaming CaptureComplete");
        assert!(
            got_overflow,
            "overflow flag must propagate from micro-frame flags"
        );
        assert_eq!(capture.samples.len(), 2);
        assert_eq!(capture.captured_cycle_count(), 1_000_000_000);
        assert_eq!(capture.samples[0].slice_u64(0, 2), 0b11);
        assert_eq!(capture.samples[1].slice_u64(0, 2), 0b11);

        cmd_tx.send_blocking(DebuggerCommand::Stop).unwrap();
        stop.store(true, Ordering::Relaxed);
        let reg_reads = handle.join().unwrap();
        // Only the initial arm status read (6 regs) and optional pre-stop read (6 regs) should run;
        // live streaming snapshots must NOT stall JTAG with periodic read_status() polls!
        assert!(
            reg_reads <= 12,
            "live streaming should not issue periodic read_status() polls (got {reg_reads} reg reads)"
        );
    }

    #[test]
    fn stop_emits_idle_status_when_partial_stream_snapshot_is_empty() {
        // Balanced stream containing only an orphan RLE_LONG (no DATA word yet -> empty snapshot).
        let transport = MockStreamingTransport::new(vec![0x8000_0010], 0);
        let mut client = DebugClient::new(transport);

        let stop = Arc::new(AtomicBool::new(false));
        let frame_pending = Arc::new(AtomicBool::new(false));
        let (cmd_tx, cmd_rx) = async_channel::unbounded();
        let (evt_tx, evt_rx) = async_channel::unbounded();

        let worker_stop = stop.clone();
        let worker_pending = frame_pending.clone();
        let handle = thread::spawn(move || {
            run_client_loop(&mut client, &worker_stop, &worker_pending, &cmd_rx, &evt_tx).unwrap();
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
            }))
            .unwrap();
        // Wait briefly for the streaming poll to consume the orphan word.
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
}
