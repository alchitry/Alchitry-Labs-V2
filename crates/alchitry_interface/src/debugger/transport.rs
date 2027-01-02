//! Transport-agnostic word-oriented debugger trait, single-BSCANE2 (`USER4`)
//! JTAG transport, and high-level Protocol v2 `DebugClient`.

use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::xilinx_jtag::{Instruction, XilinxJtag};

use super::protocol::{
    CAP_FLEX_POW2, CAP_RLE_WORD, CTRL_ARM, CTRL_FORCE_TRIGGER, CTRL_RLE_ENABLE, CTRL_STOP,
    CTRL_STREAM_MODE, CaptureState, CoreInfo, CoreStatus, MAGIC_MASK, MAGIC_PREFIX,
    MICRO_FRAME_BYTES, OP_CFG_SHIFT, OP_REG_READ, OP_REG_WRITE, OP_STATUS, OP_STATUS_FLUSH,
    OP_STREAM_BURST, PROTOCOL_VERSION, REG_CAPS, REG_CTRL, REG_DECIM_CFG, REG_DROPPED_TOTAL,
    REG_GAP_DELTA, REG_GAP_INFO, REG_GAP_LEN, REG_GEOMETRY, REG_MAGIC_VER, REG_PACK_CFG,
    REG_RAM_INFO, REG_SAMPLE_CNT_HI, REG_SAMPLE_CNT_LO, REG_SCHEMA_HI, REG_SCHEMA_LO, REG_STATUS,
    REG_TRIG_CFG, REG_TRIG_POS_LO, REG_WRITE_PTR, RawGapRecord, SLOTS_PER_FRAME,
    STATUS_ALIVE_NIBBLE, TriggerRule, encode_basic_trigger_rules, parse_micro_frames,
};

pub use super::protocol::MicroFrame;

/// Default JTAG TCK frequency for hardware debugger sessions (15 MHz).
pub const DEFAULT_DEBUG_TCK_HZ: f64 = 15_000_000.0;

/// Maximum 64-byte micro-frames per single FT2232H MPSSE USB burst
/// (`1 + 63 * 64 = 4,033` bytes <= 4,080-byte MPSSE packet, up to 945 words).
pub const MAX_JTAG_BURST_FRAMES: usize = 63;

/// Result of one streaming readout burst, including wire slot occupancy
/// and overflow/sequence diagnostics for real-time bandwidth metering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamBurst {
    pub words: Vec<u32>,
    pub valid_slots: usize,
    pub total_slots: usize,
    pub last_flags: u8,
    pub any_overflow: bool,
    pub seq_gaps: u32,
}

/// Transport-agnostic register/config/word-stream interface to an on-chip debugger core.
///
/// Lockstep byte-serial transports (JTAG / SPI) parse 64-byte micro-frames internally
/// inside [`Self::read_stream_words`] / [`Self::read_stream_burst`], while future high-speed
/// transports (such as an `Interfaces/ft.luc`-backed FT600/FT601 Ft+ adapter streaming
/// 32 bits/clock @ 100 MHz) return aligned 32-bit words directly without micro-frame overhead.
pub trait DebugTransport {
    fn status(&mut self) -> Result<u8>;
    fn flush_stream(&mut self) -> Result<()>;
    fn read_reg(&mut self, addr: u8) -> Result<u32>;
    fn write_reg(&mut self, addr: u8, value: u32) -> Result<()>;
    fn shift_config(&mut self, bytes: &[u8]) -> Result<()>;
    fn read_stream_words(&mut self, max_words: usize) -> Result<(Vec<u32>, u8)>;

    /// Reads up to `max_words` 32-bit stream words along with wire occupancy and
    /// overflow/sequence telemetry for real-time bandwidth metering.
    fn read_stream_burst(&mut self, max_words: usize) -> Result<StreamBurst> {
        let (words, last_flags) = self.read_stream_words(max_words)?;
        let valid_slots = words.len();
        let total_slots = max_words.max(valid_slots);
        let any_overflow = ((last_flags >> 3) & 1) != 0;
        Ok(StreamBurst {
            words,
            valid_slots,
            total_slots,
            last_flags,
            any_overflow,
            seq_gaps: 0,
        })
    }
}

impl<T: DebugTransport + ?Sized> DebugTransport for Box<T> {
    fn status(&mut self) -> Result<u8> {
        (**self).status()
    }

    fn flush_stream(&mut self) -> Result<()> {
        (**self).flush_stream()
    }

    fn read_reg(&mut self, addr: u8) -> Result<u32> {
        (**self).read_reg(addr)
    }

    fn write_reg(&mut self, addr: u8, value: u32) -> Result<()> {
        (**self).write_reg(addr, value)
    }

    fn shift_config(&mut self, bytes: &[u8]) -> Result<()> {
        (**self).shift_config(bytes)
    }

    fn read_stream_words(&mut self, max_words: usize) -> Result<(Vec<u32>, u8)> {
        (**self).read_stream_words(max_words)
    }

    fn read_stream_burst(&mut self, max_words: usize) -> Result<StreamBurst> {
        (**self).read_stream_burst(max_words)
    }
}

/// Single-`BSCANE2` (`USER4`) JTAG transport for Artix-7 boards (Au / Au+ / Au V2 / Pt V2).
pub struct JtagDebugTransport {
    jtag: XilinxJtag,
    instruction: Instruction,
    core_id: u8,
    ir_selected: bool,
    stream_tx_buf: Vec<u8>,
    stream_rx_buf: Vec<u8>,
}

impl JtagDebugTransport {
    pub fn new(mut jtag: XilinxJtag) -> Result<Self> {
        // Minimize FTDI USB latency timer (Mpsse::init defaults to 16 ms) so
        // live JTAG register polls and streaming bursts run at full wire speed.
        jtag.jtag_mut().ftdi_mut().set_latency_timer(1)?;
        jtag.jtag_mut().ftdi_mut().usb_purge_buffers()?;
        jtag.jtag_mut().set_freq(DEFAULT_DEBUG_TCK_HZ)?;
        Ok(Self {
            jtag,
            instruction: Instruction::User4,
            core_id: 0,
            ir_selected: false,
            stream_tx_buf: Vec::new(),
            stream_rx_buf: Vec::new(),
        })
    }

    pub fn with_tck_freq(mut self, freq_hz: f64) -> Result<Self> {
        self.jtag.jtag_mut().set_freq(freq_hz)?;
        Ok(self)
    }

    pub fn with_instruction(mut self, instruction: Instruction) -> Self {
        self.instruction = instruction;
        self.ir_selected = false;
        self
    }

    pub fn with_core_id(mut self, core_id: u8) -> Self {
        self.core_id = core_id & 0x0F;
        self
    }

    pub fn into_inner(self) -> XilinxJtag {
        self.jtag
    }

    fn ensure_ir(&mut self) -> Result<()> {
        if !self.ir_selected {
            self.jtag.set_ir(self.instruction)?;
            self.ir_selected = true;
        }
        Ok(())
    }

    fn cmd(&self, opcode: u8) -> u8 {
        opcode | (self.core_id & 0x0F)
    }

    fn shift_dr_bytes(jtag: &mut XilinxJtag, tx: &[u8], rx: Option<&mut [u8]>) -> Result<()> {
        jtag.jtag_mut().shift_dr(tx.len() * 8, tx, rx, |_| {})
    }

    fn shift_bytes(&mut self, tx: &[u8], rx: Option<&mut [u8]>) -> Result<()> {
        self.ensure_ir()?;
        Self::shift_dr_bytes(&mut self.jtag, tx, rx)
    }

    /// Reads raw 64-byte micro-frames over JTAG `OP_STREAM_BURST`, reusing scratch buffers.
    pub fn read_stream_frames(&mut self, frame_count: usize) -> Result<Vec<MicroFrame>> {
        if frame_count == 0 {
            return Ok(Vec::new());
        }
        self.ensure_ir()?;
        let total = 1 + frame_count * MICRO_FRAME_BYTES;
        if self.stream_tx_buf.len() != total {
            self.stream_tx_buf.resize(total, 0);
        }
        if self.stream_rx_buf.len() != total {
            self.stream_rx_buf.resize(total, 0);
        }
        self.stream_tx_buf[0] = self.cmd(OP_STREAM_BURST);
        Self::shift_dr_bytes(
            &mut self.jtag,
            &self.stream_tx_buf,
            Some(&mut self.stream_rx_buf),
        )?;
        parse_micro_frames(&self.stream_rx_buf[1..])
    }
}

impl DebugTransport for JtagDebugTransport {
    fn status(&mut self) -> Result<u8> {
        let tx = [self.cmd(OP_STATUS)];
        let mut rx = [0u8; 1];
        self.shift_bytes(&tx, Some(&mut rx))?;
        Ok(rx[0])
    }

    fn flush_stream(&mut self) -> Result<()> {
        // 1 cmd byte + 33 dummy bytes = 264 TCK edges, draining stream_fifo cleanly
        let mut tx = [0u8; 34];
        tx[0] = self.cmd(OP_STATUS_FLUSH);
        self.shift_bytes(&tx, None)
    }

    fn read_reg(&mut self, addr: u8) -> Result<u32> {
        let tx = [self.cmd(OP_REG_READ), addr, 0, 0, 0, 0, 0, 0];
        let mut rx = [0u8; 8];
        self.shift_bytes(&tx, Some(&mut rx))?;
        Ok(u32::from_le_bytes([rx[4], rx[5], rx[6], rx[7]]))
    }

    fn write_reg(&mut self, addr: u8, value: u32) -> Result<()> {
        let b = value.to_le_bytes();
        let tx = [self.cmd(OP_REG_WRITE), addr, b[0], b[1], b[2], b[3]];
        self.shift_bytes(&tx, None)
    }

    fn shift_config(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut tx = Vec::with_capacity(1 + bytes.len());
        tx.push(self.cmd(OP_CFG_SHIFT));
        tx.extend_from_slice(bytes);
        self.shift_bytes(&tx, None)
    }

    fn read_stream_words(&mut self, max_words: usize) -> Result<(Vec<u32>, u8)> {
        let burst = self.read_stream_burst(max_words)?;
        Ok((burst.words, burst.last_flags))
    }

    fn read_stream_burst(&mut self, max_words: usize) -> Result<StreamBurst> {
        if max_words == 0 {
            return Ok(StreamBurst::default());
        }
        let frame_count = max_words
            .div_ceil(SLOTS_PER_FRAME)
            .clamp(1, MAX_JTAG_BURST_FRAMES);
        let frames = self.read_stream_frames(frame_count)?;
        let frames_received = frames.len();
        let mut words = Vec::with_capacity(frames.iter().map(|f| f.words.len()).sum());
        let mut last_flags = 0u8;
        let mut any_overflow = false;
        let mut seq_gaps = 0u32;
        let mut prev_seq: Option<u8> = None;
        for frame in frames {
            last_flags = frame.flags;
            if ((frame.flags >> 3) & 1) != 0 {
                any_overflow = true;
            }
            if let Some(prev) = prev_seq {
                let expected = (prev + 1) & 0x0F;
                if frame.seq != expected {
                    seq_gaps = seq_gaps.saturating_add(1);
                }
            }
            prev_seq = Some(frame.seq);
            words.extend(frame.words);
        }
        let valid_slots = words.len();
        let total_slots = frame_count.max(frames_received) * SLOTS_PER_FRAME;
        Ok(StreamBurst {
            words,
            valid_slots,
            total_slots,
            last_flags,
            any_overflow,
            seq_gaps,
        })
    }
}

/// High-level Protocol v2 controller wrapping any [`DebugTransport`].
pub struct DebugClient<T: DebugTransport> {
    transport: T,
}

impl<T: DebugTransport> DebugClient<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    pub fn into_inner(self) -> T {
        self.transport
    }

    /// Reads and validates the core's Protocol v2 Discovery ROM.
    pub fn discover(&mut self) -> Result<CoreInfo> {
        let status_byte = self.transport.status()?;
        if (status_byte & 0x0F) != STATUS_ALIVE_NIBBLE {
            return Err(InterfaceError::Mpsse(format!(
                "debugger bridge not detected (status byte 0x{status_byte:02X}, expected low nibble 0x{STATUS_ALIVE_NIBBLE:X})"
            )));
        }

        let magic_ver = self.transport.read_reg(REG_MAGIC_VER)?;
        if (magic_ver & MAGIC_MASK) != MAGIC_PREFIX {
            return Err(InterfaceError::Mpsse(format!(
                "invalid debugger discovery magic 0x{magic_ver:08X}"
            )));
        }
        let version = (magic_ver & 0xFF) as u8;
        if version != PROTOCOL_VERSION {
            return Err(InterfaceError::Mpsse(format!(
                "unsupported debugger protocol v{version} (expected v{PROTOCOL_VERSION}; rebuild bitstream)"
            )));
        }

        let schema_lo = self.transport.read_reg(REG_SCHEMA_LO)?;
        let schema_hi = self.transport.read_reg(REG_SCHEMA_HI)?;
        let geom = self.transport.read_reg(REG_GEOMETRY)?;
        let ram = self.transport.read_reg(REG_RAM_INFO)?;
        let caps = self.transport.read_reg(REG_CAPS)?;

        Ok(CoreInfo {
            protocol_version: version,
            schema_hash: (u64::from(schema_hi) << 32) | u64::from(schema_lo),
            capture_width: (geom & 0x03FF) as u16,
            probe_width: ((geom >> 10) & 0x03FF) as u16,
            trigger_width: ((geom >> 20) & 0x03FF) as u16,
            ram_width: ((ram >> 24) & 0xFF) as u8,
            ram_depth: ((ram >> 8) & 0xFFFF) as u16,
            page_words: (ram & 0xFF) as u8,
            capabilities: caps,
        })
    }

    /// Reads the live FSM state, pointers, sample counters, and overflow counter.
    pub fn read_status(&mut self) -> Result<CoreStatus> {
        let status = self.transport.read_reg(REG_STATUS)?;
        let wptr_reg = self.transport.read_reg(REG_WRITE_PTR)?;
        let cnt_lo = self.transport.read_reg(REG_SAMPLE_CNT_LO)?;
        let cnt_hi = self.transport.read_reg(REG_SAMPLE_CNT_HI)?;
        let trig_pos = self.transport.read_reg(REG_TRIG_POS_LO)?;
        let dropped = self.transport.read_reg(REG_DROPPED_TOTAL)?;

        Ok(CoreStatus {
            state: CaptureState::from((status & 0x07) as u8),
            wrapped: ((status >> 3) & 1) != 0,
            overflow_seen: ((status >> 4) & 1) != 0,
            has_data: ((status >> 16) & 1) != 0,
            write_ptr: (wptr_reg & 0xFFFF) as u16,
            sample_count: (u64::from(cnt_hi) << 32) | u64::from(cnt_lo),
            trigger_pos: trig_pos,
            dropped_cycles: dropped,
        })
    }

    /// Reads only the non-destructive `REG_DROPPED_TOTAL` counter (1 register round-trip),
    /// safe to issue at a low cadence during live streaming without disturbing `stream_fifo`.
    pub fn read_dropped_cycles(&mut self) -> Result<u32> {
        self.transport.read_reg(REG_DROPPED_TOTAL)
    }

    /// Drains all currently completed streaming overflow gap records from `dbg_mem_ctrl`'s
    /// gap queue (`REG_GAP_INFO` / `REG_GAP_DELTA` / `REG_GAP_LEN`).
    ///
    /// Returns `(records, stream_paused)` where `stream_paused` indicates whether the
    /// hardware front-end is currently paused waiting for the BRAM FIFO to drain.
    pub fn drain_gap_events(&mut self) -> Result<(Vec<RawGapRecord>, bool)> {
        const MAX_GAP_DRAIN_PAIRS: usize = 64;
        const MAX_PREFETCH_RETRIES: usize = 16;

        let mut out = Vec::new();
        let mut paused = false;
        let mut prefetch_retries = 0usize;
        while out.len() < MAX_GAP_DRAIN_PAIRS {
            let info = self.transport.read_reg(REG_GAP_INFO)?;
            let count = (info & 0xFFFF) as usize;
            let front_valid = ((info >> 16) & 1) != 0;
            paused = ((info >> 17) & 1) != 0;
            if count == 0 {
                break;
            }
            if !front_valid {
                prefetch_retries += 1;
                if prefetch_retries >= MAX_PREFETCH_RETRIES {
                    break;
                }
                continue;
            }
            prefetch_retries = 0;
            let accepted_delta = self.transport.read_reg(REG_GAP_DELTA)?;
            let dropped_cycles = self.transport.read_reg(REG_GAP_LEN)?;
            out.push(RawGapRecord {
                accepted_delta,
                dropped_cycles,
            });
        }
        Ok((out, paused))
    }

    /// Programs trigger rules, optional compactor/packer configuration, post-trigger
    /// depth, holdoff, and decimation divider based on `info.capabilities`.
    #[allow(clippy::too_many_arguments)]
    pub fn configure_capture(
        &mut self,
        info: &CoreInfo,
        rules: &[TriggerRule],
        enable_mask: &[bool],
        post_trigger_words: u16,
        holdoff: u16,
        decim_div: u32,
    ) -> Result<()> {
        let expected_trig = usize::from(info.trigger_width);
        if rules.len() != expected_trig {
            return Err(InterfaceError::InvalidArgument(format!(
                "trigger rule count ({}) does not match core trigger_width ({expected_trig})",
                rules.len()
            )));
        }
        if info.has_compactor() {
            let capture_w = usize::from(info.capture_width).max(1);
            let cfg_bytes = super::decoder::encode_compactor_config(rules, enable_mask, capture_w)?;
            self.transport.shift_config(&cfg_bytes)?;
            let pack_cfg = if info.has_cap(CAP_FLEX_POW2) {
                let (k_active, log2_k) = super::decoder::pow2_pack_params(enable_mask)?;
                u32::from(k_active) | (u32::from(log2_k) << 12)
            } else {
                let k_active = enable_mask.iter().filter(|&&b| b).count() as u16;
                u32::from(k_active)
            };
            self.transport.write_reg(REG_PACK_CFG, pack_cfg)?;
        } else if !rules.is_empty() {
            let cfg_bytes = encode_basic_trigger_rules(rules);
            self.transport.shift_config(&cfg_bytes)?;
        }
        let eff_holdoff = if info.has_holdoff() && info.trigger_width > 0 {
            holdoff
        } else {
            0
        };
        let trig_cfg = u32::from(post_trigger_words) | (u32::from(eff_holdoff) << 16);
        self.transport.write_reg(REG_TRIG_CFG, trig_cfg)?;
        if info.has_decimation() {
            self.transport
                .write_reg(REG_DECIM_CFG, decim_div & 0x00FF_FFFF)?;
        }
        Ok(())
    }

    /// Arms a triggered capture or starts real-time streaming (with optional RLE).
    pub fn arm_with_options(&mut self, stream_mode: bool, rle_enable: bool) -> Result<()> {
        self.transport.write_reg(REG_CTRL, CTRL_STOP)?;
        self.transport.flush_stream()?;
        let ctrl = CTRL_ARM
            | if stream_mode { CTRL_STREAM_MODE } else { 0 }
            | if rle_enable { CTRL_RLE_ENABLE } else { 0 };
        self.transport.write_reg(REG_CTRL, ctrl)
    }

    /// Arms a triggered capture or starts real-time streaming with default options.
    pub fn arm(&mut self, stream_mode: bool) -> Result<()> {
        self.arm_with_options(stream_mode, false)
    }

    /// Forces an armed trigger capture to fire immediately.
    pub fn force_trigger(&mut self) -> Result<()> {
        self.transport.write_reg(REG_CTRL, CTRL_FORCE_TRIGGER)
    }

    /// Stops capture or streaming and resets the capture FSM to `Idle`.
    pub fn stop(&mut self) -> Result<()> {
        self.transport.write_reg(REG_CTRL, CTRL_STOP)?;
        self.transport.flush_stream()
    }

    /// Drains all captured 32-bit readout words after a triggered capture reaches `Done`.
    pub fn drain_capture(&mut self, info: &CoreInfo) -> Result<(CoreStatus, Vec<u32>)> {
        let status = self.read_status()?;
        let expected_entries = if status.wrapped {
            usize::from(info.ram_depth)
        } else {
            usize::from(status.write_ptr)
        };
        let is_word_rle = info.has_cap(CAP_RLE_WORD);
        let max_words = if is_word_rle {
            let cw = usize::from(info.capture_width);
            let pkt_words = if cw <= 24 { 1 } else { 1 + cw.div_ceil(32) };
            // Allow extra words for inline trigger marker + trailing coalesced RLE_LONG
            expected_entries * pkt_words + 4
        } else {
            expected_entries * info.words_per_entry()
        };

        let mut out = Vec::with_capacity(max_words);
        let mut empty_polls = 0usize;
        while out.len() < max_words {
            let rem = max_words - out.len();
            let req_words = rem.clamp(1, MAX_JTAG_BURST_FRAMES * SLOTS_PER_FRAME);
            let (words, _flags) = self.transport.read_stream_words(req_words)?;
            if words.is_empty() {
                empty_polls += 1;
                if let Ok(live) = self.read_status()
                    && !live.has_data
                {
                    break;
                }
                if empty_polls >= 8 {
                    break;
                }
            } else {
                out.extend(words);
                empty_polls = 0;
            }
        }
        if !is_word_rle {
            out.truncate(max_words);
        }
        Ok((status, out))
    }

    /// Polls up to `max_words` 32-bit stream words during real-time streaming.
    pub fn poll_stream(&mut self, max_words: usize) -> Result<(Vec<u32>, u8)> {
        self.transport.read_stream_words(max_words)
    }

    /// Polls up to `max_words` 32-bit stream words and returns both payload words and
    /// wire-level slot occupancy / overflow / sequence diagnostics.
    pub fn poll_stream_burst(&mut self, max_words: usize) -> Result<StreamBurst> {
        self.transport.read_stream_burst(max_words)
    }
}
