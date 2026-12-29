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

    fn read_stream_frames(&mut self, frame_count: usize) -> Result<Vec<MicroFrame>> {
        (**self).read_stream_frames(frame_count)
    }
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
        // 1 cmd byte + 33 dummy bytes = 264 TCK edges, draining up to a 256-entry stream_fifo cleanly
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

/// Default UART baud rate for `dbg_transport_uart.luc` sessions (1 Mbaud).
pub const DEFAULT_DEBUG_UART_BAUD: u32 = 1_000_000;

/// Board-agnostic UART debug transport communicating with `Debug/dbg_transport_uart.luc`
/// (or byte-stream compatible `Debug/dbg_transport_ft.luc`) over any [`SerialDevice`].
pub struct UartDebugTransport<S: crate::usb::serial::SerialDevice> {
    serial: S,
    core_id: u8,
}

impl<S: crate::usb::serial::SerialDevice> UartDebugTransport<S> {
    pub fn new(mut serial: S, baud: u32) -> Result<Self> {
        serial.set_baudrate(baud)?;
        serial.set_timeouts(1000, 1000)?;
        serial.flush_read_buffer()?;
        Ok(Self { serial, core_id: 0 })
    }

    /// Wraps an already-configured [`SerialDevice`] without changing baud rate or timeouts.
    pub fn from_serial(serial: S) -> Self {
        Self { serial, core_id: 0 }
    }

    pub fn with_core_id(mut self, core_id: u8) -> Self {
        self.core_id = core_id & 0x0F;
        self
    }

    pub fn serial(&self) -> &S {
        &self.serial
    }

    pub fn serial_mut(&mut self) -> &mut S {
        &mut self.serial
    }

    pub fn into_inner(self) -> S {
        self.serial
    }

    fn cmd(&self, opcode: u8) -> u8 {
        opcode | (self.core_id & 0x0F)
    }

    fn write_all(&mut self, mut buf: &[u8]) -> Result<()> {
        while !buf.is_empty() {
            let n = self.serial.write_data(buf)?;
            if n == 0 {
                return Err(InterfaceError::Mpsse(
                    "UART debug transport wrote 0 bytes".into(),
                ));
            }
            buf = &buf[n..];
        }
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut offset = 0usize;
        while offset < buf.len() {
            let n = self.serial.read_data_with_timeout(&mut buf[offset..])?;
            if n == 0 {
                return Err(InterfaceError::Mpsse(format!(
                    "UART debug transport timed out after {offset}/{} bytes",
                    buf.len()
                )));
            }
            offset += n;
        }
        Ok(())
    }
}

impl<S: crate::usb::serial::SerialDevice> DebugTransport for UartDebugTransport<S> {
    fn status(&mut self) -> Result<u8> {
        self.write_all(&[self.cmd(OP_STATUS)])?;
        let mut rx = [0u8; 1];
        self.read_exact(&mut rx)?;
        Ok(rx[0])
    }

    fn flush_stream(&mut self) -> Result<()> {
        self.serial.flush_read_buffer()?;
        self.write_all(&[self.cmd(OP_STATUS_FLUSH)])?;
        let mut rx = [0u8; 1];
        self.read_exact(&mut rx)?;
        Ok(())
    }

    fn read_reg(&mut self, addr: u8) -> Result<u32> {
        self.write_all(&[self.cmd(OP_REG_READ), addr])?;
        let mut rx = [0u8; 4];
        self.read_exact(&mut rx)?;
        Ok(u32::from_le_bytes(rx))
    }

    fn write_reg(&mut self, addr: u8, value: u32) -> Result<()> {
        let b = value.to_le_bytes();
        self.write_all(&[self.cmd(OP_REG_WRITE), addr, b[0], b[1], b[2], b[3]])?;
        let mut ack = [0u8; 1];
        self.read_exact(&mut ack)?;
        if (ack[0] & 0x0F) != STATUS_ALIVE_NIBBLE {
            return Err(InterfaceError::Mpsse(format!(
                "UART write_reg invalid ACK byte 0x{:02X}",
                ack[0]
            )));
        }
        Ok(())
    }

    fn shift_config(&mut self, bytes: &[u8]) -> Result<()> {
        if bytes.len() > usize::from(u16::MAX) {
            return Err(InterfaceError::InvalidArgument(format!(
                "config payload length ({}) exceeds 65535 bytes",
                bytes.len()
            )));
        }
        let len_bytes = (bytes.len() as u16).to_le_bytes();
        let mut tx = Vec::with_capacity(3 + bytes.len());
        tx.push(self.cmd(OP_CFG_SHIFT));
        tx.extend_from_slice(&len_bytes);
        tx.extend_from_slice(bytes);
        self.write_all(&tx)?;
        let mut ack = [0u8; 1];
        self.read_exact(&mut ack)?;
        if (ack[0] & 0x0F) != STATUS_ALIVE_NIBBLE {
            return Err(InterfaceError::Mpsse(format!(
                "UART shift_config invalid ACK byte 0x{:02X}",
                ack[0]
            )));
        }
        Ok(())
    }

    fn read_stream_frames(&mut self, frame_count: usize) -> Result<Vec<MicroFrame>> {
        let mut all_frames = Vec::with_capacity(frame_count);
        let mut remaining = frame_count;
        while remaining > 0 {
            let chunk = remaining.min(255);
            self.write_all(&[self.cmd(OP_STREAM_BURST), chunk as u8])?;
            let mut raw = vec![0u8; chunk * MICRO_FRAME_BYTES];
            self.read_exact(&mut raw)?;
            all_frames.extend(parse_micro_frames(&raw)?);
            remaining -= chunk;
        }
        Ok(all_frames)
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
                "debugger bridge not detected (status byte 0x{status_byte:02X}, expected low nibble 0x{STATUS_ALIVE_NIBBLE:X})"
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

    /// Programs Balanced profile trigger rules, butterfly compactor mask,
    /// power-of-2 packing geometry, post-trigger depth, holdoff, and decimation.
    pub fn configure_balanced_capture(
        &mut self,
        rules: &[TriggerRule],
        enable_mask: &[bool],
        post_trigger_words: u16,
        holdoff: u16,
        decim_div: u32,
    ) -> Result<()> {
        let cfg_bytes =
            super::decoder::encode_balanced_config(rules, enable_mask, enable_mask.len())?;
        self.transport.shift_config(&cfg_bytes)?;
        let (k_active, log2_k) = super::decoder::balanced_pack_params(enable_mask)?;
        let pack_cfg = u32::from(k_active) | (u32::from(log2_k) << 12);
        self.transport
            .write_reg(super::protocol::REG_PACK_CFG, pack_cfg)?;
        let trig_cfg = u32::from(post_trigger_words) | (u32::from(holdoff) << 16);
        self.transport.write_reg(REG_TRIG_CFG, trig_cfg)?;
        self.transport
            .write_reg(REG_DECIM_CFG, decim_div & 0x00FF_FFFF)?;
        Ok(())
    }

    /// Programs Full profile multi-term trigger (`term0`, `term1`, `qual`),
    /// butterfly compactor mask, bit-exact active width, combine mode + optional
    /// sparse-byte delta flag, post-trigger words, holdoff, and decimation.
    #[allow(clippy::too_many_arguments)]
    pub fn configure_full_capture(
        &mut self,
        term0_rules: &[TriggerRule],
        term1_rules: &[TriggerRule],
        qual_rules: &[TriggerRule],
        enable_mask: &[bool],
        capture_width: usize,
        combine_mode: u8,
        delta_enable: bool,
        post_trigger_words: u16,
        holdoff: u16,
        decim_div: u32,
    ) -> Result<()> {
        let cfg_bytes = super::decoder::encode_full_config(
            term0_rules,
            term1_rules,
            qual_rules,
            enable_mask,
            capture_width,
        )?;
        self.transport.shift_config(&cfg_bytes)?;
        let k_active = enable_mask.iter().filter(|&&b| b).count() as u16;
        self.transport
            .write_reg(super::protocol::REG_PACK_CFG, u32::from(k_active))?;
        let trig_cfg = u32::from(post_trigger_words) | (u32::from(holdoff) << 16);
        self.transport.write_reg(REG_TRIG_CFG, trig_cfg)?;
        let adv_byte = (combine_mode & 0x7F) | if delta_enable { 0x80 } else { 0 };
        let decim_cfg = (decim_div & 0x00FF_FFFF) | (u32::from(adv_byte) << 24);
        self.transport.write_reg(REG_DECIM_CFG, decim_cfg)?;
        Ok(())
    }

    /// Arms a triggered capture or starts real-time streaming (with optional RLE / raw bypass).
    pub fn arm_with_options(
        &mut self,
        stream_mode: bool,
        rle_enable: bool,
        raw_bypass: bool,
    ) -> Result<()> {
        self.transport.write_reg(REG_CTRL, CTRL_STOP)?;
        self.transport.flush_stream()?;
        let ctrl = CTRL_ARM
            | if stream_mode { CTRL_STREAM_MODE } else { 0 }
            | if rle_enable {
                super::protocol::CTRL_RLE_ENABLE
            } else {
                0
            }
            | if raw_bypass {
                super::protocol::CTRL_RAW_BYPASS
            } else {
                0
            };
        self.transport.write_reg(REG_CTRL, ctrl)
    }

    /// Arms a triggered capture or starts real-time streaming.
    pub fn arm(&mut self, stream_mode: bool) -> Result<()> {
        self.arm_with_options(stream_mode, false, false)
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
        let expected_words = match info.profile {
            DebugProfile::Full => (expected_entries * usize::from(info.ram_width)).div_ceil(32),
            DebugProfile::Balanced => {
                let pkt_words = if info.probe_width <= 24 {
                    1
                } else {
                    1 + usize::from(info.probe_width).div_ceil(32)
                };
                expected_entries * pkt_words
            }
            DebugProfile::Simple | DebugProfile::Unknown(_) => {
                expected_entries * info.words_per_entry()
            }
        };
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
                if let Ok(live) = self.read_status()
                    && live.fifo_avail_words == 0
                {
                    break;
                }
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
