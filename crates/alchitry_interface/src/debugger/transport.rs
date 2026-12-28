//! Transport-agnostic debugger trait, single-BSCANE2 (`USER4`) JTAG transport,
//! and high-level `DebugClient`.

use crate::error::{InterfaceError, Result};
use crate::usb::ftdi::xilinx_jtag::{Instruction, XilinxJtag};

use super::protocol::{
    CTRL_ARM, CTRL_FORCE_TRIGGER, CTRL_STOP, CTRL_STREAM_MODE, CaptureState, CoreInfo, CoreStatus,
    DebugProfile, MAGIC_MASK, MAGIC_PREFIX, MICRO_FRAME_BYTES, OP_CFG_SHIFT, OP_REG_READ,
    OP_REG_WRITE, OP_STATUS, OP_STATUS_FLUSH, OP_STREAM_BURST, REG_CAPS, REG_CTRL, REG_DECIM_CFG,
    REG_DROPPED_TOTAL, REG_GEOMETRY, REG_MAGIC_VER, REG_RAM_INFO, REG_SAMPLE_CNT_HI,
    REG_SAMPLE_CNT_LO, REG_SCHEMA_HI, REG_SCHEMA_LO, REG_STATUS, REG_TRIG_CFG, REG_TRIG_POS_LO,
    REG_WRITE_PTR, STATUS_ALIVE_NIBBLE, TriggerRule, encode_basic_trigger_rules,
    parse_micro_frames,
};

pub use super::protocol::MicroFrame;

/// Default JTAG TCK frequency for hardware debugger sessions (15 MHz).
pub const DEFAULT_DEBUG_TCK_HZ: f64 = 15_000_000.0;

/// Transport-agnostic byte/register/stream interface to an on-chip debugger core.
pub trait DebugTransport {
    fn status(&mut self) -> Result<u8>;
    fn flush_stream(&mut self) -> Result<()>;
    fn read_reg(&mut self, addr: u8) -> Result<u32>;
    fn write_reg(&mut self, addr: u8, value: u32) -> Result<()>;
    fn shift_config(&mut self, bytes: &[u8]) -> Result<()>;
    fn read_stream_frames(&mut self, frame_count: usize) -> Result<Vec<MicroFrame>>;
}

/// Single-`BSCANE2` (`USER4`) JTAG transport for Artix-7 boards (Au / Au+ / Au V2 / Pt V2).
pub struct JtagDebugTransport {
    jtag: XilinxJtag,
    instruction: Instruction,
    core_id: u8,
    ir_selected: bool,
}

impl JtagDebugTransport {
    pub fn new(mut jtag: XilinxJtag) -> Result<Self> {
        jtag.jtag_mut().set_freq(DEFAULT_DEBUG_TCK_HZ)?;
        Ok(Self {
            jtag,
            instruction: Instruction::User4,
            core_id: 0,
            ir_selected: false,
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

    fn shift_bytes(&mut self, tx: &[u8], rx: Option<&mut [u8]>) -> Result<()> {
        self.ensure_ir()?;
        self.jtag.jtag_mut().shift_dr(tx.len() * 8, tx, rx, |_| {})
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
        // 1 cmd byte + 5 dummy bytes = 40 TCK edges, draining a 32-entry stream_fifo cleanly
        let tx = [self.cmd(OP_STATUS_FLUSH), 0, 0, 0, 0, 0];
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

    fn read_stream_frames(&mut self, frame_count: usize) -> Result<Vec<MicroFrame>> {
        if frame_count == 0 {
            return Ok(Vec::new());
        }
        let total = 1 + frame_count * MICRO_FRAME_BYTES;
        let mut tx = vec![0u8; total];
        tx[0] = self.cmd(OP_STREAM_BURST);
        let mut rx = vec![0u8; total];
        self.shift_bytes(&tx, Some(&mut rx))?;
        parse_micro_frames(&rx[1..])
    }
}

/// High-level controller wrapping any `DebugTransport`.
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

    /// Reads and validates the core's Discovery ROM.
    pub fn discover(&mut self) -> Result<CoreInfo> {
        let status_byte = self.transport.status()?;
        if (status_byte & 0x0F) != STATUS_ALIVE_NIBBLE {
            return Err(InterfaceError::Mpsse(format!(
                "debugger JTAG bridge not detected (status byte 0x{status_byte:02X}, expected low nibble 0x{STATUS_ALIVE_NIBBLE:X})"
            )));
        }

        let magic_ver = self.transport.read_reg(REG_MAGIC_VER)?;
        if (magic_ver & MAGIC_MASK) != MAGIC_PREFIX {
            return Err(InterfaceError::Mpsse(format!(
                "invalid debugger discovery magic 0x{magic_ver:08X}"
            )));
        }

        let schema_lo = self.transport.read_reg(REG_SCHEMA_LO)?;
        let schema_hi = self.transport.read_reg(REG_SCHEMA_HI)?;
        let geom = self.transport.read_reg(REG_GEOMETRY)?;
        let ram = self.transport.read_reg(REG_RAM_INFO)?;
        let caps = self.transport.read_reg(REG_CAPS)?;

        Ok(CoreInfo {
            protocol_version: (magic_ver & 0xFF) as u8,
            schema_hash: (u64::from(schema_hi) << 32) | u64::from(schema_lo),
            profile: DebugProfile::from(((geom >> 24) & 0xFF) as u8),
            probe_width: ((geom >> 12) & 0x0FFF) as u16,
            capture_width: (geom & 0x0FFF) as u16,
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
            fifo_avail_words: ((status >> 16) & 0xFFFF) as u16,
            write_ptr: (wptr_reg & 0xFFFF) as u16,
            last_fill: ((wptr_reg >> 16) & 0xFF) as u8,
            sample_count: (u64::from(cnt_hi) << 32) | u64::from(cnt_lo),
            trigger_pos: trig_pos,
            dropped_cycles: dropped,
        })
    }

    /// Programs per-signal trigger rules, post-trigger depth, holdoff, and decimation divider.
    pub fn configure_basic_capture(
        &mut self,
        rules: &[TriggerRule],
        post_trigger_words: u16,
        holdoff: u16,
        decim_div: u32,
    ) -> Result<()> {
        let cfg_bytes = encode_basic_trigger_rules(rules);
        self.transport.shift_config(&cfg_bytes)?;
        let trig_cfg = u32::from(post_trigger_words) | (u32::from(holdoff) << 16);
        self.transport.write_reg(REG_TRIG_CFG, trig_cfg)?;
        self.transport
            .write_reg(REG_DECIM_CFG, decim_div & 0x00FF_FFFF)?;
        Ok(())
    }

    /// Arms a triggered capture or starts real-time streaming.
    pub fn arm(&mut self, stream_mode: bool) -> Result<()> {
        self.transport.write_reg(REG_CTRL, CTRL_STOP)?;
        self.transport.flush_stream()?;
        let ctrl = CTRL_ARM | if stream_mode { CTRL_STREAM_MODE } else { 0 };
        self.transport.write_reg(REG_CTRL, ctrl)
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
        let expected_words = expected_entries * info.words_per_entry();
        let mut out = Vec::with_capacity(expected_words);

        let mut empty_polls = 0usize;
        while out.len() < expected_words {
            let rem = expected_words - out.len();
            let frames_to_read = rem.div_ceil(super::protocol::SLOTS_PER_FRAME).clamp(1, 64);
            let frames = self.transport.read_stream_frames(frames_to_read)?;
            let before = out.len();
            for frame in frames {
                out.extend(frame.words);
            }
            if out.len() == before {
                empty_polls += 1;
                if empty_polls >= 8 {
                    break;
                }
            } else {
                empty_polls = 0;
            }
        }
        out.truncate(expected_words);
        Ok((status, out))
    }

    /// Polls `frame_count` 64-byte micro-frames during real-time streaming.
    pub fn poll_stream(&mut self, frame_count: usize) -> Result<(Vec<u32>, u8)> {
        let frames = self.transport.read_stream_frames(frame_count)?;
        let mut words = Vec::new();
        let mut last_flags = 0u8;
        for frame in frames {
            last_flags = frame.flags;
            words.extend(frame.words);
        }
        Ok((words, last_flags))
    }
}
