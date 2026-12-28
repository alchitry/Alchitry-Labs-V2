//! Background USB/JTAG/UART worker for live Hardware Debugger sessions.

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
    UsbUtil, XilinxInstruction, XilinxJtag,
    debugger::{
        CAP_BIT_EXACT, CAP_BITSTREAM_RLE, CAP_COMPACTOR, CAP_POW2_PACK, CAP_WORD_RLE, CaptureState,
        CoreInfo, CoreStatus, DebugClient, DebugProfile, DebugTransport, DecodedCapture,
        JtagDebugTransport, TriggerRule, UartDebugTransport, decode_balanced_stream,
        decode_full_paged_bitstream, decode_full_raw_bitstream, decode_simple_raw,
    },
};

const MAX_STREAM_BUFFER_WORDS: usize = 65_536;
const STREAM_UI_UPDATE_INTERVAL: Duration = Duration::from_millis(200);
const TRIGGER_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DebuggerTransportMode {
    Jtag { tck_hz: u32, chain: u8 },
    Uart { baud: u32 },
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
    board: Board,
    index: usize,
    mode: DebuggerTransportMode,
) -> Result<Box<dyn DebugTransport>, String> {
    match mode {
        DebuggerTransportMode::Jtag { tck_hz, chain } => {
            if board.family() != FpgaFamily::Artix7 {
                return Err(format!(
                    "{} does not support JTAG USERx tunneling — switch transport to UART.",
                    board.name()
                ));
            }
            let ftdi = UsbUtil::open_ftdi_device(Some(board), index)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!("Could not open {} JTAG device {}", board.name(), index + 1)
                })?;
            let jtag = XilinxJtag::init(ftdi, board).map_err(|e| e.to_string())?;
            let transport = JtagDebugTransport::new(jtag)
                .map_err(|e| e.to_string())?
                .with_tck_freq(f64::from(tck_hz.max(100_000)))
                .map_err(|e| e.to_string())?
                .with_instruction(chain_to_instruction(chain));
            Ok(Box::new(transport))
        }
        DebuggerTransportMode::Uart { baud } => {
            let serial = UsbUtil::open_serial(board, index)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!(
                        "Could not open {} serial device {}",
                        board.name(),
                        index + 1
                    )
                })?;
            let transport =
                UartDebugTransport::new(serial, baud.max(9600)).map_err(|e| e.to_string())?;
            Ok(Box::new(transport))
        }
    }
}

pub(crate) fn debugger_worker(
    board: Board,
    index: usize,
    mode: DebuggerTransportMode,
    stop: Arc<AtomicBool>,
    commands: async_channel::Receiver<DebuggerCommand>,
    events: async_channel::Sender<DebuggerEvent>,
) {
    let result = (|| -> Result<(), String> {
        let _lock = UsbUtil::lock()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let transport = open_transport(board, index, mode)?;
        let mut client = DebugClient::new(transport);
        run_client_loop(&mut client, &stop, &commands, &events)
    })();
    if let Err(error) = result {
        let _ = events.send_blocking(DebuggerEvent::Error(error));
    }
    let _ = events.send_blocking(DebuggerEvent::Closed);
}

struct ActiveCapture {
    req: ArmCaptureRequest,
    stream_words: Vec<u32>,
    last_emit: Instant,
}

pub(crate) fn run_client_loop<T: DebugTransport>(
    client: &mut DebugClient<T>,
    stop: &AtomicBool,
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
                    if let Err(err) = program_and_arm(client, &info, &req) {
                        let _ = events.send_blocking(DebuggerEvent::Error(err));
                        active = None;
                    } else {
                        if let Ok(status) = client.read_status() {
                            let _ = events.send_blocking(DebuggerEvent::Status(status));
                        }
                        active = Some(ActiveCapture {
                            req,
                            stream_words: Vec::new(),
                            last_emit: Instant::now(),
                        });
                    }
                }
                DebuggerCommand::ForceTrigger => {
                    if let Err(err) = client.force_trigger() {
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                    }
                }
                DebuggerCommand::Stop => {
                    active = None;
                    if let Err(err) = client.stop() {
                        let _ = events.send_blocking(DebuggerEvent::Error(err.to_string()));
                    } else if let Ok(status) = client.read_status() {
                        let _ = events.send_blocking(DebuggerEvent::Status(status));
                    }
                }
            }
        }

        if let Some(cap) = active.as_mut() {
            if cap.req.stream_mode {
                match client.poll_stream(16) {
                    Ok((words, _flags)) => {
                        if !words.is_empty() {
                            cap.stream_words.extend_from_slice(&words);
                            if cap.stream_words.len() > MAX_STREAM_BUFFER_WORDS {
                                let excess = cap.stream_words.len() - MAX_STREAM_BUFFER_WORDS;
                                cap.stream_words.drain(0..excess);
                            }
                        }
                        if !cap.stream_words.is_empty()
                            && cap.last_emit.elapsed() >= STREAM_UI_UPDATE_INTERVAL
                        {
                            cap.last_emit = Instant::now();
                            let status = client.read_status().unwrap_or(CoreStatus {
                                state: CaptureState::Streaming,
                                wrapped: false,
                                overflow_seen: false,
                                fifo_avail_words: 0,
                                write_ptr: 0,
                                last_fill: 0,
                                sample_count: cap.stream_words.len() as u64,
                                trigger_pos: 0,
                                dropped_cycles: 0,
                            });
                            if let Ok(decoded) =
                                decode_capture(&info, &cap.req, &status, &cap.stream_words)
                            {
                                let _ = events.send_blocking(DebuggerEvent::CaptureComplete {
                                    status,
                                    capture: decoded,
                                    streaming_update: true,
                                });
                            }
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
            decode_full_paged_bitstream(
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
            decode_full_raw_bitstream(probe_w, &mask, total_valid_bits, raw_words, status)
                .map_err(|e| e.to_string())
        }
    } else if info.profile == DebugProfile::Balanced
        || (info.has_cap(CAP_COMPACTOR) && info.has_cap(CAP_POW2_PACK))
    {
        decode_balanced_stream(probe_w, &mask, raw_words, status).map_err(|e| e.to_string())
    } else {
        decode_simple_raw(probe_w, raw_words, status).map_err(|e| e.to_string())
    }
}
