//! Wire protocol constants, register map, trigger encoding, and micro-frame parsing
//! for the Alchitry in-chip hardware debugger (`Debug/dbg_defs.luc`).

use crate::error::{InterfaceError, Result};

pub const MAGIC_VER: u32 = 0x4144_4201; // "ADB" + version 1
pub const MAGIC_MASK: u32 = 0xFFFF_FF00;
pub const MAGIC_PREFIX: u32 = 0x4144_4200;
pub const PROTOCOL_VERSION: u8 = 1;

pub const PROFILE_SIMPLE: u8 = 0x01;
pub const PROFILE_BALANCED: u8 = 0x02;
pub const PROFILE_FULL: u8 = 0x03;

pub const CAP_COMPACTOR: u32 = 1 << 0;
pub const CAP_POW2_PACK: u32 = 1 << 1;
pub const CAP_BIT_EXACT: u32 = 1 << 2;
pub const CAP_WORD_RLE: u32 = 1 << 3;
pub const CAP_BITSTREAM_RLE: u32 = 1 << 4;
pub const CAP_ADV_TRIGGER: u32 = 1 << 5;
pub const CAP_STREAMING: u32 = 1 << 6;
pub const CAP_PRETRIGGER: u32 = 1 << 7;

pub const REG_MAGIC_VER: u8 = 0x00;
pub const REG_SCHEMA_LO: u8 = 0x04;
pub const REG_SCHEMA_HI: u8 = 0x08;
pub const REG_GEOMETRY: u8 = 0x0C;
pub const REG_RAM_INFO: u8 = 0x10;
pub const REG_CAPS: u8 = 0x14;
pub const REG_CTRL: u8 = 0x18;
pub const REG_PACK_CFG: u8 = 0x1C;
pub const REG_TRIG_CFG: u8 = 0x20;
pub const REG_DECIM_CFG: u8 = 0x24;
pub const REG_STATUS: u8 = 0x28;
pub const REG_WRITE_PTR: u8 = 0x2C;
pub const REG_SAMPLE_CNT_LO: u8 = 0x30;
pub const REG_SAMPLE_CNT_HI: u8 = 0x34;
pub const REG_TRIG_POS_LO: u8 = 0x38;
pub const REG_DROPPED_TOTAL: u8 = 0x3C;

pub const CTRL_ARM: u32 = 1 << 0;
pub const CTRL_FORCE_TRIGGER: u32 = 1 << 1;
pub const CTRL_STOP: u32 = 1 << 2;
pub const CTRL_STREAM_MODE: u32 = 1 << 3;
pub const CTRL_RLE_ENABLE: u32 = 1 << 4;
pub const CTRL_RAW_BYPASS: u32 = 1 << 5;

pub const OP_STATUS: u8 = 0x00;
pub const OP_STATUS_FLUSH: u8 = 0x20;
pub const OP_REG_READ: u8 = 0x40;
pub const OP_REG_WRITE: u8 = 0x80;
pub const OP_CFG_SHIFT: u8 = 0xC0;
pub const OP_STREAM_BURST: u8 = 0xE0;

pub const STATUS_ALIVE_NIBBLE: u8 = 0x0A;
pub const STREAM_SYNC_BYTE: u8 = 0x5A;
pub const MICRO_FRAME_BYTES: usize = 64;
pub const SLOTS_PER_FRAME: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugProfile {
    Simple,
    Balanced,
    Full,
    Unknown(u8),
}

impl From<u8> for DebugProfile {
    fn from(value: u8) -> Self {
        match value {
            PROFILE_SIMPLE => Self::Simple,
            PROFILE_BALANCED => Self::Balanced,
            PROFILE_FULL => Self::Full,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureState {
    Idle,
    Armed,
    PostTrigger,
    Done,
    Streaming,
    Unknown(u8),
}

impl From<u8> for CaptureState {
    fn from(value: u8) -> Self {
        match value {
            0 => Self::Idle,
            1 => Self::Armed,
            2 => Self::PostTrigger,
            3 => Self::Done,
            4 => Self::Streaming,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TriggerRule {
    #[default]
    DontCare = 0,
    Low = 1,
    High = 2,
    Rising = 3,
    Falling = 4,
    AnyEdge = 5,
}

impl TriggerRule {
    pub const fn code(self) -> u8 {
        self as u8
    }
}

/// Static Discovery ROM metadata reported by a synthesized debugger core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreInfo {
    pub protocol_version: u8,
    pub schema_hash: u64,
    pub profile: DebugProfile,
    pub probe_width: u16,
    pub capture_width: u16,
    pub ram_width: u8,
    pub ram_depth: u16,
    pub page_words: u8,
    pub capabilities: u32,
}

impl CoreInfo {
    pub fn words_per_entry(&self) -> usize {
        (self.ram_width as usize).div_ceil(32).max(1)
    }

    pub fn has_cap(&self, cap: u32) -> bool {
        (self.capabilities & cap) != 0
    }
}

/// Live status snapshot read from a debugger core's status/counter registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoreStatus {
    pub state: CaptureState,
    pub wrapped: bool,
    pub overflow_seen: bool,
    pub fifo_avail_words: u16,
    pub write_ptr: u16,
    pub last_fill: u8,
    pub sample_count: u64,
    pub trigger_pos: u32,
    pub dropped_cycles: u32,
}

impl CoreStatus {
    /// Builds a lightweight status snapshot synthesized from streaming micro-frame flags
    /// and incremental counters without issuing a full 6-register JTAG status read.
    pub const fn streaming_snapshot(
        state: CaptureState,
        overflow_seen: bool,
        sample_count: u64,
        dropped_cycles: u32,
    ) -> Self {
        Self {
            state,
            wrapped: false,
            overflow_seen,
            fifo_avail_words: 0,
            write_ptr: 0,
            last_fill: 0,
            sample_count,
            trigger_pos: 0,
            dropped_cycles,
        }
    }

    /// Builds an idle status snapshot with the given committed sample count.
    pub const fn idle(sample_count: u64) -> Self {
        Self::streaming_snapshot(CaptureState::Idle, false, sample_count, 0)
    }
}

/// One parsed 64-byte JTAG streaming micro-frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicroFrame {
    pub words: Vec<u32>,
    pub valid_mask: u16,
    pub flags: u8,
    pub seq: u8,
}

/// Packs an LSB-first serial bit sequence into bytes with leading zero padding so
/// that right-shifting `8 * ceil(bits.len() / 8)` bits into a `bits.len()`-wide
/// shift register lands `bits[0]` at bit 0 and `bits[len - 1]` at the MSB.
pub fn pack_serial_config_bits(bits: &[bool]) -> Vec<u8> {
    if bits.is_empty() {
        return Vec::new();
    }
    let total_bytes = bits.len().div_ceil(8);
    let pad_bits = total_bytes * 8 - bits.len();
    let mut out = vec![0u8; total_bytes];
    for (i, &bit) in bits.iter().enumerate() {
        if bit {
            let pos = pad_bits + i;
            out[pos / 8] |= 1u8 << (pos % 8);
        }
    }
    out
}

/// Encodes per-signal 3-bit trigger rules for `dbg_trigger_basic.luc`.
pub fn encode_basic_trigger_rules(rules: &[TriggerRule]) -> Vec<u8> {
    let mut bits = Vec::with_capacity(rules.len() * 3);
    for rule in rules {
        let code = rule.code();
        bits.push((code & 1) != 0);
        bits.push((code & 2) != 0);
        bits.push((code & 4) != 0);
    }
    pack_serial_config_bits(&bits)
}

/// Parses a slice of concatenated 64-byte micro-frames returned by `OP_STREAM_BURST`.
pub fn parse_micro_frames(raw: &[u8]) -> Result<Vec<MicroFrame>> {
    let (chunks, remainder) = raw.as_chunks::<MICRO_FRAME_BYTES>();
    if !remainder.is_empty() {
        return Err(InterfaceError::InvalidArgument(format!(
            "stream burst payload length ({}) must be a multiple of {MICRO_FRAME_BYTES}",
            raw.len()
        )));
    }
    let mut frames = Vec::with_capacity(chunks.len());
    for (idx, chunk) in chunks.iter().enumerate() {
        if chunk[0] != STREAM_SYNC_BYTE {
            return Err(InterfaceError::Mpsse(format!(
                "micro-frame {idx} missing sync byte 0x{STREAM_SYNC_BYTE:02X} (got 0x{:02X})",
                chunk[0]
            )));
        }
        let valid_mask = u16::from_le_bytes([chunk[61], chunk[62]]) & 0x7FFF;
        let flags_seq = chunk[63];
        let mut words = Vec::with_capacity(valid_mask.count_ones() as usize);
        for slot in 0..SLOTS_PER_FRAME {
            if ((valid_mask >> slot) & 1) != 0 {
                let off = 1 + slot * 4;
                words.push(u32::from_le_bytes([
                    chunk[off],
                    chunk[off + 1],
                    chunk[off + 2],
                    chunk[off + 3],
                ]));
            }
        }
        frames.push(MicroFrame {
            words,
            valid_mask,
            flags: (flags_seq >> 4) & 0x0F,
            seq: flags_seq & 0x0F,
        });
    }
    Ok(frames)
}
