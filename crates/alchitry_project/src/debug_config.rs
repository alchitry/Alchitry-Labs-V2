//! Project-level hardware debugger configuration, composable geometry resolution,
//! resource estimation, and bitstream manifest schema (Protocol v2).

use std::path::{Path, PathBuf};

use alchitry_boards::{Board, BoardResources, FpgaFamily};
use serde::{Deserialize, Serialize};

/// Orthogonal capability bitmask flags (must match `Debug/dbg_defs.luc`).
pub const CAP_FLEX_POW2: u32 = 1 << 0;
pub const CAP_FLEX_BYTE: u32 = 1 << 1;
pub const CAP_RLE_WORD: u32 = 1 << 2;
pub const CAP_RLE_BYTE_STREAM: u32 = 1 << 3;
pub const CAP_RLE_DELTA: u32 = 1 << 4;
pub const CAP_STREAMING: u32 = 1 << 5;
pub const CAP_PRETRIGGER: u32 = 1 << 6;
pub const CAP_INLINE_TRIG: u32 = 1 << 7;
pub const CAP_DECIMATION: u32 = 1 << 8;
pub const CAP_HOLDOFF: u32 = 1 << 9;

/// Independently toggleable optional hardware debugger capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DebuggerFeatures {
    /// Include continuous elastic FIFO streaming + cycle-exact overflow gap queue.
    pub streaming: bool,
    /// Include 24-bit sample decimation divider (`REG_DECIM_CFG`).
    pub decimation: bool,
    /// Include 16-bit trigger match-skip holdoff counter (`REG_TRIG_CFG[31:16]`).
    pub holdoff: bool,
}

impl DebuggerFeatures {
    pub const fn all() -> Self {
        Self {
            streaming: true,
            decimation: true,
            holdoff: true,
        }
    }

    pub const fn minimal() -> Self {
        Self {
            streaming: false,
            decimation: false,
            holdoff: false,
        }
    }
}

/// Independently configurable flexible-buffer axis for the hardware debugger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlexibleBufferMode {
    /// Fixed capture width equal to total probed bits (zero compactor/packer LUTs).
    None,
    /// Butterfly compactor + zero-barrel-shifter power-of-2 lane packing (max 128b).
    #[default]
    PowerOfTwo,
    /// Butterfly compactor + 8-bit sub-byte packer + byte-exact packing (supports
    /// decoupled PROBE_WIDTH <= 256 -> CAPTURE_WIDTH <= 128).
    ByteExact,
}

impl FlexibleBufferMode {
    pub const fn id(self) -> u8 {
        match self {
            Self::None => 0,
            Self::PowerOfTwo => 1,
            Self::ByteExact => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::PowerOfTwo => "Pow2",
            Self::ByteExact => "Byte",
        }
    }
}

/// Independently configurable hardware compression axis for the hardware debugger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugRleMode {
    /// Uncompressed capture stream.
    Off,
    /// Whole-sample RLE compression (word-aligned RLE for `None`/`PowerOfTwo`, or
    /// byte-aligned RLE without delta crossbar for `ByteExact`).
    #[default]
    Word,
    /// Byte-aligned short/long RLE + Sparse-Byte Delta encoding.
    Byte,
}

impl DebugRleMode {
    pub const fn id(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Word => 1,
            Self::Byte => 2,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Word => "Word",
            Self::Byte => "Byte",
        }
    }
}

/// Transport adapter selection for the hardware debugger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugTransportChoice {
    #[default]
    Auto,
    Jtag,
    Spi,
    Ft,
}

impl DebugTransportChoice {
    pub const fn resolve_for_board(self, board: Board) -> Self {
        match self {
            Self::Auto => match board.family() {
                FpgaFamily::Artix7 => Self::Jtag,
                FpgaFamily::Ice40 => Self::Spi,
            },
            other => other,
        }
    }
}

/// Resolved concrete RTL geometry for any of the 9 `(FlexibleBufferMode, DebugRleMode)` combinations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DebuggerGeometry {
    pub flex_buffer: FlexibleBufferMode,
    pub rle_mode: DebugRleMode,
    pub probe_width: u32,
    pub capture_width: u32,
    pub trigger_width: u32,
    pub ram_width: u32,
    pub ram_depth: u32,
    pub page_words: u32,
    pub tag_width: u32,
    pub capabilities: u32,
}

impl DebuggerGeometry {
    /// Resolves and validates concrete hardware geometry with all optional features enabled
    /// and all probed bits marked triggerable.
    pub fn resolve(
        board: Board,
        raw_probe_width: u32,
        requested_capture_width: Option<u32>,
        requested_ram_depth: u32,
        requested_page_words: u32,
        flex_buffer: FlexibleBufferMode,
        rle_mode: DebugRleMode,
    ) -> Result<Self, String> {
        Self::resolve_with_options(
            board,
            raw_probe_width,
            raw_probe_width.max(1),
            requested_capture_width,
            requested_ram_depth,
            requested_page_words,
            flex_buffer,
            rle_mode,
            DebuggerFeatures::all(),
        )
    }

    /// Resolves and validates concrete hardware geometry for a board, triggerable width,
    /// and optional hardware feature flags.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_with_options(
        board: Board,
        raw_probe_width: u32,
        raw_trigger_width: u32,
        requested_capture_width: Option<u32>,
        requested_ram_depth: u32,
        requested_page_words: u32,
        flex_buffer: FlexibleBufferMode,
        rle_mode: DebugRleMode,
        features: DebuggerFeatures,
    ) -> Result<Self, String> {
        let raw_total = raw_probe_width.max(1);
        if raw_trigger_width > raw_total {
            return Err(format!(
                "triggerable width ({raw_trigger_width}b) exceeds total tapped width ({raw_total}b)"
            ));
        }
        let probe_width = match flex_buffer {
            FlexibleBufferMode::None => {
                let max_w = match rle_mode {
                    DebugRleMode::Off => 255,
                    DebugRleMode::Word => 240,
                    DebugRleMode::Byte => 128,
                };
                if raw_total > max_w {
                    return Err(format!(
                        "total tapped width ({raw_total}b) exceeds maximum {max_w}b for Buffer=None, RLE={}",
                        rle_mode.label()
                    ));
                }
                raw_total
            }
            FlexibleBufferMode::PowerOfTwo => {
                if raw_total > 128 {
                    return Err(format!(
                        "total tapped width ({raw_total}b) exceeds maximum 128b for Buffer=Pow2"
                    ));
                }
                raw_total.max(2).next_power_of_two()
            }
            FlexibleBufferMode::ByteExact => {
                if raw_total > 256 {
                    return Err(format!(
                        "total tapped width ({raw_total}b) exceeds maximum 256b for Buffer=Byte"
                    ));
                }
                // Sub-byte packing outputs full 8-bit bytes; pad narrower probes to 8b so bits [7:raw_total] are never truncated.
                raw_total.max(8)
            }
        };

        let trigger_width = raw_trigger_width;

        let capture_width = match flex_buffer {
            FlexibleBufferMode::ByteExact => requested_capture_width
                .unwrap_or(probe_width)
                .clamp(8, probe_width.min(128)),
            FlexibleBufferMode::None | FlexibleBufferMode::PowerOfTwo => probe_width,
        };

        let ram_depth = requested_ram_depth
            .clamp(32, 32_768)
            .next_power_of_two()
            .min(32_768);

        let uses_word_rle =
            rle_mode == DebugRleMode::Word && flex_buffer != FlexibleBufferMode::ByteExact;
        let uses_delta_rle = rle_mode == DebugRleMode::Byte
            || (flex_buffer == FlexibleBufferMode::ByteExact && rle_mode == DebugRleMode::Word);
        let enable_delta = rle_mode == DebugRleMode::Byte;

        let (ram_width, tag_width, page_words) = if uses_word_rle {
            let tag = choose_word_rle_tag_width(board.family(), capture_width);
            (capture_width + tag, tag, 0)
        } else if uses_delta_rle {
            let num_bytes = capture_width.div_ceil(8);
            // Guarantee RAM_BYTES >= num_bytes + 2 and multiple of 4 (32-bit aligned, zero gearbox)
            let ram_bytes = (num_bytes + 2).div_ceil(4) * 4;
            let max_pw = ram_depth.min(128);
            let min_pw = ram_depth.min(16);
            let pw = requested_page_words
                .clamp(min_pw, max_pw)
                .next_power_of_two()
                .min(max_pw);
            (ram_bytes * 8, 0, pw)
        } else if flex_buffer == FlexibleBufferMode::ByteExact {
            // (ByteExact, Off): raw byte-exact packer into 32-bit-multiple BRAM words
            let num_bytes = capture_width.div_ceil(8);
            let ram_bytes = num_bytes.div_ceil(4) * 4;
            (ram_bytes * 8, 0, 0)
        } else {
            // (None, Off) or (PowerOfTwo, Off)
            (capture_width, 0, 0)
        };

        let mut caps = CAP_PRETRIGGER;
        if features.streaming {
            caps |= CAP_STREAMING;
        }
        if features.decimation {
            caps |= CAP_DECIMATION;
        }
        if features.holdoff && trigger_width > 0 {
            caps |= CAP_HOLDOFF;
        }
        match flex_buffer {
            FlexibleBufferMode::None => {}
            FlexibleBufferMode::PowerOfTwo => caps |= CAP_FLEX_POW2,
            FlexibleBufferMode::ByteExact => caps |= CAP_FLEX_BYTE,
        }
        if uses_word_rle {
            caps |= CAP_RLE_WORD | CAP_INLINE_TRIG;
        }
        if uses_delta_rle {
            caps |= CAP_RLE_BYTE_STREAM | CAP_INLINE_TRIG;
        }
        if enable_delta {
            caps |= CAP_RLE_DELTA;
        }

        Ok(Self {
            flex_buffer,
            rle_mode,
            probe_width,
            capture_width,
            trigger_width,
            ram_width,
            ram_depth,
            page_words,
            tag_width,
            capabilities: caps,
        })
    }

    pub const fn uses_word_rle(self) -> bool {
        (self.capabilities & CAP_RLE_WORD) != 0
    }

    pub const fn uses_delta_rle(self) -> bool {
        (self.capabilities & CAP_RLE_BYTE_STREAM) != 0
    }

    pub const fn enable_delta(self) -> bool {
        (self.capabilities & CAP_RLE_DELTA) != 0
    }

    pub const fn uses_byte_packer(self) -> bool {
        self.uses_delta_rle() || matches!(self.flex_buffer, FlexibleBufferMode::ByteExact)
    }

    pub const fn paged_byte_packer(self) -> bool {
        self.uses_delta_rle()
    }

    pub const fn has_streaming(self) -> bool {
        (self.capabilities & CAP_STREAMING) != 0
    }

    pub const fn has_decimation(self) -> bool {
        (self.capabilities & CAP_DECIMATION) != 0
    }

    pub const fn has_holdoff(self) -> bool {
        (self.capabilities & CAP_HOLDOFF) != 0
    }

    pub const fn has_flex_buffer(self) -> bool {
        !matches!(self.flex_buffer, FlexibleBufferMode::None)
    }
}

/// Picks `TAG_WIDTH` in `4..=8` to avoid spilling onto an extra BRAM/EBR tile
/// when 4 tag bits fit cleanly (e.g. 32b + 4b = 36b fits 1x RAMB36E1 on Artix-7).
const fn choose_word_rle_tag_width(family: FpgaFamily, capture_width: u32) -> u32 {
    let max_tag = if capture_width + 8 <= 255 {
        8
    } else if 255 > capture_width {
        255 - capture_width
    } else {
        4
    };
    if max_tag <= 4 {
        return 4;
    }
    let tile_w = match family {
        FpgaFamily::Artix7 => 36,
        FpgaFamily::Ice40 => 16,
    };
    if (capture_width + 4).div_ceil(tile_w) < (capture_width + max_tag).div_ceil(tile_w) {
        4
    } else {
        max_tag
    }
}

/// Per-stage and total FPGA resource estimate for a debugger configuration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebuggerResourceEstimate {
    pub board_resources: BoardResources,
    pub geometry: DebuggerGeometry,
    /// Base registers, memory controller, and transport adapter logic units.
    pub base_and_transport_logic: u32,
    /// Per-bit basic trigger matcher logic units.
    pub trigger_logic: u32,
    /// Compactor, pow2/sub-byte packer, and raw byte packer logic units.
    pub flexible_buffer_logic: u32,
    /// Word RLE + coalescer or Byte-Delta RLE + paged byte packer logic units.
    pub compression_logic: u32,
    /// Total estimated LUTs (Artix-7) or LCs (iCE40).
    pub total_logic_units: u32,
    /// Estimated logic percentage of the target board (`0.0..`).
    pub logic_percent: f32,
    /// Exact capture block-RAM tile count in half-tiles (`2` = 1 `RAMB36E1` or 1 `EBR4K`).
    /// On iCE40 this is always even (`ebr_count * 2`); on Artix-7 odd values represent `.5` (`RAMB18E1`).
    pub bram_blocks_x2: u32,
    /// Estimated block-RAM percentage of the target board (`0.0..`).
    pub bram_percent: f32,
}

impl DebuggerResourceEstimate {
    /// Returns block-RAM count as a floating-point number of board tiles (e.g. `0.5`, `2.0`, `8.0`).
    pub fn bram_blocks(self) -> f32 {
        self.bram_blocks_x2 as f32 * 0.5
    }

    /// Formats the block-RAM count cleanly (e.g. `"0.5"`, `"2"`, `"8"`).
    pub fn format_bram_blocks(self) -> String {
        if self.bram_blocks_x2.is_multiple_of(2) {
            format!("{}", self.bram_blocks_x2 / 2)
        } else {
            format!("{}.5", self.bram_blocks_x2 / 2)
        }
    }

    /// Returns true if estimated usage stays within 100% of board logic and block RAM.
    pub fn fits_board(self) -> bool {
        self.logic_percent <= 100.0 && self.bram_percent <= 100.0
    }
}

/// Computes exact BRAM/EBR tile usage (in half-tiles) for a capture `simple_dual_port_ram`.
pub const fn estimate_capture_bram_x2(family: FpgaFamily, ram_width: u32, ram_depth: u32) -> u32 {
    let w = if ram_width == 0 { 1 } else { ram_width };
    let d = if ram_depth == 0 { 16 } else { ram_depth };
    match family {
        FpgaFamily::Ice40 => {
            // SB_RAM40_4K native configurations: 256x16, 512x8, 1024x4, 2048x2
            let ebr_w = if d <= 256 {
                16
            } else if d <= 512 {
                8
            } else if d <= 1024 {
                4
            } else {
                2
            };
            let depth_tiles = if d > 2048 { d.div_ceil(2048) } else { 1 };
            let ebrs = w.div_ceil(ebr_w) * depth_tiles;
            ebrs * 2
        }
        FpgaFamily::Artix7 => {
            // RAMB18E1 (1 half-tile) vs RAMB36E1 (2 half-tiles) in Simple Dual-Port mode:
            //   <= 512:   RAMB18=36b, RAMB36=72b
            //   <= 1024:  RAMB18=18b, RAMB36=36b
            //   <= 2048:  RAMB18=9b,  RAMB36=18b
            //   <= 4096:  RAMB18=4b,  RAMB36=9b
            //   <= 8192:  RAMB18=2b,  RAMB36=4b
            //   <= 16384: RAMB18=1b,  RAMB36=2b
            //   <= 32768: RAMB36=1b
            if d <= 512 {
                w.div_ceil(36)
            } else if d <= 1024 {
                w.div_ceil(18)
            } else if d <= 2048 {
                w.div_ceil(9)
            } else if d <= 4096 {
                let by_18 = w.div_ceil(4);
                let by_36 = w.div_ceil(9) * 2;
                if by_18 < by_36 { by_18 } else { by_36 }
            } else if d <= 8192 {
                let by_18 = w.div_ceil(2);
                let by_36 = w.div_ceil(4) * 2;
                if by_18 < by_36 { by_18 } else { by_36 }
            } else if d <= 16384 {
                let by_36 = w.div_ceil(2) * 2;
                if w < by_36 { w } else { by_36 }
            } else {
                w * 2
            }
        }
    }
}

/// Estimates LUT/LC and BRAM/EBR resource utilization for a live debugger configuration.
///
/// If the requested width exceeds hard RTL bounds, this clamps the probe width for
/// estimation so the UI can still render a live estimate alongside any validation message.
#[allow(clippy::too_many_arguments)]
pub fn estimate_debugger_resources(
    board: Board,
    raw_probe_width: u32,
    raw_trigger_width: u32,
    requested_capture_width: Option<u32>,
    requested_ram_depth: u32,
    requested_page_words: u32,
    flex_buffer: FlexibleBufferMode,
    rle_mode: DebugRleMode,
    transport: DebugTransportChoice,
    features: DebuggerFeatures,
) -> DebuggerResourceEstimate {
    let max_probe = match flex_buffer {
        FlexibleBufferMode::None => match rle_mode {
            DebugRleMode::Off => 255,
            DebugRleMode::Word => 240,
            DebugRleMode::Byte => 128,
        },
        FlexibleBufferMode::PowerOfTwo => 128,
        FlexibleBufferMode::ByteExact => 256,
    };
    let clamped_probe = raw_probe_width.clamp(1, max_probe);
    let clamped_trig = raw_trigger_width.min(clamped_probe);
    let geometry = DebuggerGeometry::resolve_with_options(
        board,
        clamped_probe,
        clamped_trig,
        requested_capture_width,
        requested_ram_depth,
        requested_page_words,
        flex_buffer,
        rle_mode,
        features,
    )
    .expect("clamped probe width always produces valid geometry");

    let family = board.family();
    let resolved_transport = transport.resolve_for_board(board);
    let is_ice40 = family == FpgaFamily::Ice40;
    let pw = geometry.probe_width;
    let cw = geometry.capture_width;
    let tw = geometry.trigger_width;
    let num_bytes = cw.div_ceil(8);
    let ram_bytes = geometry.ram_width.div_ceil(8);

    // 1. Base register bank + zero-bubble mem_ctrl + transport adapter.
    //    Calibrated against 51 100 MHz Au (openXC7) and Cu (IceStorm) synthesis builds
    //    covering lean defaults, individual feature gates, and partial/zero triggers.
    let base_core = match (family, resolved_transport) {
        (FpgaFamily::Ice40, _) => 930 + (geometry.ram_width * 13) / 2,
        (FpgaFamily::Artix7, DebugTransportChoice::Jtag | DebugTransportChoice::Auto) => {
            695 + (geometry.ram_width * 5) / 4
        }
        (FpgaFamily::Artix7, DebugTransportChoice::Spi) => 515 + (geometry.ram_width * 5) / 4,
        (FpgaFamily::Artix7, DebugTransportChoice::Ft) => 465 + (geometry.ram_width * 5) / 4,
    };
    let stream_logic = if features.streaming {
        if is_ice40 { 840 } else { 555 }
    } else {
        0
    };
    let decim_logic = if features.decimation {
        if is_ice40 { 135 } else { 95 }
    } else {
        0
    };
    let flex_reg_logic = if geometry.has_flex_buffer() {
        if is_ice40 { 45 } else { 20 }
    } else {
        0
    };
    let base_and_transport_logic = base_core + stream_logic + decim_logic + flex_reg_logic;

    // 2. Pipelined per-bit trigger matcher (omitted entirely when trigger_width == 0).
    //    When active, includes the 3-stage probe data pipeline (PW) plus per-bit rule matchers (TW).
    let trigger_logic = if tw == 0 {
        0
    } else {
        let holdoff_logic = if features.holdoff {
            if is_ice40 { 115 } else { 45 }
        } else {
            0
        };
        if is_ice40 {
            8 + pw * 3 + (tw * 19) / 2 + holdoff_logic
        } else {
            10 + pw + tw / 3 + holdoff_logic
        }
    };

    // 3. Flexible buffer stages (3-stage butterfly compactor + pow2/sub-byte packer + byte-exact)
    let compactor_stages = if pw <= 1 {
        0
    } else {
        u32::BITS - (pw - 1).leading_zeros()
    };
    let compactor_logic = if is_ice40 {
        (compactor_stages * pw * 5) / 2
    } else {
        (compactor_stages * pw * 9) / 10
    };
    let flexible_buffer_logic = match flex_buffer {
        FlexibleBufferMode::None => 0,
        FlexibleBufferMode::PowerOfTwo => {
            let pow2_pack = if is_ice40 {
                cw * 3 + 75
            } else {
                (cw * 15) / 16 + 50
            };
            compactor_logic + pow2_pack
        }
        FlexibleBufferMode::ByteExact => {
            let sub_byte = if is_ice40 { 110 } else { 45 };
            let byte_exact_packer = if rle_mode == DebugRleMode::Off {
                // Raw byte-exact packer (PAGED = 0, Stage 1 bypassed)
                if is_ice40 {
                    ram_bytes * 36 + 75
                } else {
                    ram_bytes * 16 + 65
                }
            } else {
                // Runtime-variable active_bytes/rle_off_r overhead inside delta_rle + paged packer
                if is_ice40 {
                    ram_bytes * 18 + 50
                } else {
                    ram_bytes * 8 + 20
                }
            };
            compactor_logic + sub_byte + byte_exact_packer
        }
    };

    // 4. Compression stages
    let compression_logic = if geometry.uses_word_rle() {
        // dbg_word_rle + dbg_rle_coalescer
        if is_ice40 {
            240 + (cw * 15) / 4
        } else {
            215 + (cw * 5) / 4
        }
    } else if geometry.uses_delta_rle() {
        // dbg_delta_rle (with O(B log B) 4-stage inverse-butterfly byte compactor when delta is on)
        // + paged dbg_byte_packer (Stage 1 keyframe shifter + 2-stage byte-lane accumulator)
        let delta_stages = if num_bytes <= 1 {
            0
        } else {
            u32::BITS - (num_bytes - 1).leading_zeros()
        };
        if is_ice40 {
            let delta_extra = if geometry.enable_delta() {
                num_bytes * delta_stages * 13
            } else {
                0
            };
            let rle_logic = 280 + num_bytes * 44 + delta_extra;
            let packer_logic = 200 + ram_bytes * 88;
            rle_logic + packer_logic
        } else {
            let delta_extra = if geometry.enable_delta() {
                num_bytes * delta_stages * 8
            } else {
                0
            };
            let rle_logic = 195 + num_bytes * 22 + delta_extra;
            let packer_logic = 195 + ram_bytes * 40;
            rle_logic + packer_logic
        }
    } else {
        0
    };

    let total_logic_units =
        base_and_transport_logic + trigger_logic + flexible_buffer_logic + compression_logic;
    // On iCE40, the streaming gap queue infers 1 dedicated 4 Kb EBR (+2 half-blocks) only when streaming is enabled.
    let gap_queue_bram_x2 = if is_ice40 && features.streaming { 2 } else { 0 };
    let bram_blocks_x2 = estimate_capture_bram_x2(family, geometry.ram_width, geometry.ram_depth)
        + gap_queue_bram_x2;
    let board_resources = board.resources();
    let logic_percent = (total_logic_units as f32 / board_resources.logic_units as f32) * 100.0;
    let bram_percent = ((bram_blocks_x2 as f32 * 0.5) / board_resources.bram_blocks as f32) * 100.0;

    DebuggerResourceEstimate {
        board_resources,
        geometry,
        base_and_transport_logic,
        trigger_logic,
        flexible_buffer_logic,
        compression_logic,
        total_logic_units,
        logic_percent,
        bram_blocks_x2,
        bram_percent,
    }
}

const fn default_true() -> bool {
    true
}

/// One user-selected signal to tap into the hardware debugger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugProbeSignal {
    /// Hierarchical Lucid path (e.g. `"ctr.q"`, `"u_uart.rx_data"`, `"led"`).
    pub path: String,
    /// Optional explicit bit width (resolved automatically from analysis if omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    /// Optional display radix hint (`"hex"`, `"unsigned"`, `"signed"`, `"binary"`, `"ascii"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radix: Option<String>,
    /// Whether this signal can participate in hardware trigger conditions (defaults to `true`).
    #[serde(default = "default_true")]
    pub triggerable: bool,
}

/// Signals tapped in a single capture clock domain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugProbeDomain {
    pub clock: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_freq_hz: Option<u64>,
    #[serde(default)]
    pub signals: Vec<DebugProbeSignal>,
}

/// Project-level hardware debugger configuration (stored in `.alp` or sibling `debug.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub flex_buffer: FlexibleBufferMode,
    #[serde(default)]
    pub rle_mode: DebugRleMode,
    #[serde(default)]
    pub enable_streaming: bool,
    #[serde(default)]
    pub enable_decimation: bool,
    #[serde(default)]
    pub enable_holdoff: bool,
    #[serde(default)]
    pub transport: DebugTransportChoice,
    #[serde(default = "default_ram_depth")]
    pub ram_depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_width: Option<u32>,
    #[serde(default = "default_page_words")]
    pub page_words: u32,
    #[serde(default = "default_jtag_chain")]
    pub jtag_chain: u8,
    #[serde(default)]
    pub domains: Vec<DebugProbeDomain>,
}

const fn default_ram_depth() -> u32 {
    1024
}

const fn default_page_words() -> u32 {
    64
}

const fn default_jtag_chain() -> u8 {
    4
}

impl Default for DebugConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            flex_buffer: FlexibleBufferMode::default(),
            rle_mode: DebugRleMode::default(),
            enable_streaming: false,
            enable_decimation: false,
            enable_holdoff: false,
            transport: DebugTransportChoice::Auto,
            ram_depth: default_ram_depth(),
            capture_width: None,
            page_words: default_page_words(),
            jtag_chain: default_jtag_chain(),
            domains: Vec::new(),
        }
    }
}

impl DebugConfig {
    pub const fn features(&self) -> DebuggerFeatures {
        DebuggerFeatures {
            streaming: self.enable_streaming,
            decimation: self.enable_decimation,
            holdoff: self.enable_holdoff,
        }
    }

    /// Sibling JSON file path (`<project_dir>/debug.json`) for storing debug probe selections.
    pub fn sidecar_path(alp_path: &Path) -> PathBuf {
        alp_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("debug.json")
    }

    /// Loads `<project_dir>/debug.json` if present, returning an explicit error if the file
    /// exists on disk with malformed JSON.
    pub fn try_load_sidecar(alp_path: &Path) -> Result<Option<Self>, String> {
        let path = Self::sidecar_path(alp_path);
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .map_err(|e| format!("failed to parse {}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("failed to read {}: {e}", path.display())),
        }
    }

    pub fn load_sidecar(alp_path: &Path) -> Option<Self> {
        Self::try_load_sidecar(alp_path).ok().flatten()
    }

    pub fn save_sidecar(&self, alp_path: &Path) -> std::io::Result<PathBuf> {
        let path = Self::sidecar_path(alp_path);
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&path, text)?;
        Ok(path)
    }
}

/// One concrete tapped signal recorded in `debug_manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSignal {
    pub lucid_path: String,
    pub lsb: u32,
    pub width: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radix: Option<String>,
    #[serde(default = "default_true")]
    pub triggerable: bool,
}

/// Build-time manifest emitted alongside the bitstream so the host IDE verifies
/// `schema_hash` against the Discovery ROM and maps bit slices back to Lucid names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugManifest {
    pub schema_hash: u64,
    pub board: String,
    pub flex_buffer: FlexibleBufferMode,
    pub rle_mode: DebugRleMode,
    pub transport: DebugTransportChoice,
    pub probe_width: u32,
    pub capture_width: u32,
    #[serde(default)]
    pub trigger_width: u32,
    pub ram_width: u32,
    pub ram_depth: u32,
    pub page_words: u32,
    pub capabilities: u32,
    pub jtag_chain: u8,
    pub clock_signal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock_freq_hz: Option<u64>,
    pub signals: Vec<ManifestSignal>,
}

impl DebugManifest {
    /// Deterministic 64-bit FNV-1a schema hash over the manifest geometry, capabilities, and signals.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_schema_hash(
        flex_buffer: FlexibleBufferMode,
        rle_mode: DebugRleMode,
        probe_width: u32,
        capture_width: u32,
        trigger_width: u32,
        ram_width: u32,
        ram_depth: u32,
        page_words: u32,
        capabilities: u32,
        clock_signal: &str,
        signals: &[ManifestSignal],
    ) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |bytes: &[u8]| {
            for &b in bytes {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0000_0100_0000_01B3);
            }
        };
        mix(&[2, flex_buffer.id(), rle_mode.id()]);
        mix(&probe_width.to_le_bytes());
        mix(&capture_width.to_le_bytes());
        mix(&trigger_width.to_le_bytes());
        mix(&ram_width.to_le_bytes());
        mix(&ram_depth.to_le_bytes());
        mix(&page_words.to_le_bytes());
        mix(&capabilities.to_le_bytes());
        mix(clock_signal.as_bytes());
        for sig in signals {
            mix(sig.lucid_path.as_bytes());
            mix(&sig.lsb.to_le_bytes());
            mix(&sig.width.to_le_bytes());
            mix(&[u8::from(sig.triggerable)]);
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_nine_combinations_resolve_within_rtl_and_rom_bounds() {
        let flex_modes = [
            FlexibleBufferMode::None,
            FlexibleBufferMode::PowerOfTwo,
            FlexibleBufferMode::ByteExact,
        ];
        let rle_modes = [DebugRleMode::Off, DebugRleMode::Word, DebugRleMode::Byte];

        for board in [Board::Cu, Board::Au, Board::PtV2T200] {
            for flex in flex_modes {
                for rle in rle_modes {
                    for raw_w in [1, 3, 8, 12, 16, 24, 32, 48, 64, 96, 128] {
                        let g = DebuggerGeometry::resolve(board, raw_w, None, 1024, 64, flex, rle)
                            .unwrap_or_else(|e| {
                                panic!(
                                    "failed to resolve ({board:?}, {flex:?}, {rle:?}, w={raw_w}): {e}"
                                )
                            });
                        assert!(
                            (1..=255).contains(&g.ram_width),
                            "ram_width {} out of 8-bit ROM range for ({flex:?}, {rle:?}, w={raw_w})",
                            g.ram_width
                        );
                        if g.uses_byte_packer() {
                            assert_eq!(
                                g.ram_width % 32,
                                0,
                                "byte packer BRAM width {} must be a multiple of 32 bits",
                                g.ram_width
                            );
                        }
                        if g.uses_delta_rle() {
                            let num_bytes = g.capture_width.div_ceil(8);
                            assert!(
                                g.ram_width / 8 >= num_bytes + 2,
                                "paged byte packer RAM_BYTES must be >= NUM_BYTES + 2"
                            );
                            assert!(g.page_words >= 16);
                        }
                        if g.uses_word_rle() {
                            assert!((4..=8).contains(&g.tag_width));
                            assert_eq!(g.ram_width, g.capture_width + g.tag_width);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn byte_exact_word_rle_uses_delta_rle_without_delta_flag() {
        let g = DebuggerGeometry::resolve(
            Board::Au,
            24,
            None,
            1024,
            64,
            FlexibleBufferMode::ByteExact,
            DebugRleMode::Word,
        )
        .unwrap();
        assert!(g.uses_delta_rle());
        assert!(!g.enable_delta());
        assert!(!g.uses_word_rle());
        assert_eq!(g.capabilities & CAP_FLEX_BYTE, CAP_FLEX_BYTE);
        assert_eq!(g.capabilities & CAP_RLE_BYTE_STREAM, CAP_RLE_BYTE_STREAM);
        assert_eq!(g.capabilities & CAP_RLE_DELTA, 0);
        assert_eq!(g.ram_width, 64); // 3 bytes + 2 = 5 -> rounds up to 8 bytes (64b)
    }

    #[test]
    fn artix7_32bit_word_rle_picks_4bit_tag_to_fit_single_ramb36() {
        let g = DebuggerGeometry::resolve(
            Board::Au,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
        )
        .unwrap();
        assert_eq!(g.tag_width, 4);
        assert_eq!(g.ram_width, 36);
        let est = estimate_debugger_resources(
            Board::Au,
            32,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            DebugTransportChoice::Auto,
            DebuggerFeatures::all(),
        );
        assert_eq!(est.bram_blocks_x2, 2); // exactly 1.0 RAMB36E1
    }

    #[test]
    fn ice40_ebr_estimate_matches_hw_tile_count() {
        // 16b x 2048 -> 8 SB_RAM40_4K EBR tiles (2048x2 each -> 8 tiles = 16 half-tiles)
        assert_eq!(estimate_capture_bram_x2(FpgaFamily::Ice40, 16, 2048), 16);
        // 32b x 512 -> 4 SB_RAM40_4K EBR tiles (512x8 each -> 4 tiles = 8 half-tiles)
        assert_eq!(estimate_capture_bram_x2(FpgaFamily::Ice40, 32, 512), 8);
    }

    #[test]
    fn resource_estimator_scales_monotonically_with_features_and_trigger_width() {
        let no_trig_min = estimate_debugger_resources(
            Board::Cu,
            32,
            0,
            None,
            1024,
            64,
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            DebugTransportChoice::Spi,
            DebuggerFeatures::minimal(),
        );
        let partial_trig_min = estimate_debugger_resources(
            Board::Cu,
            32,
            8,
            None,
            1024,
            64,
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            DebugTransportChoice::Spi,
            DebuggerFeatures::minimal(),
        );
        let full_trig_min = estimate_debugger_resources(
            Board::Cu,
            32,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            DebugTransportChoice::Spi,
            DebuggerFeatures::minimal(),
        );
        let full_all = estimate_debugger_resources(
            Board::Cu,
            32,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            DebugTransportChoice::Spi,
            DebuggerFeatures::all(),
        );
        assert_eq!(no_trig_min.trigger_logic, 0);
        assert!(no_trig_min.total_logic_units < partial_trig_min.total_logic_units);
        assert!(partial_trig_min.total_logic_units < full_trig_min.total_logic_units);
        assert!(full_trig_min.total_logic_units < full_all.total_logic_units);
        assert_eq!(no_trig_min.bram_blocks_x2 + 2, full_all.bram_blocks_x2);

        let base = estimate_debugger_resources(
            Board::Au,
            32,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::None,
            DebugRleMode::Off,
            DebugTransportChoice::Jtag,
            DebuggerFeatures::all(),
        );
        let pow2_word = estimate_debugger_resources(
            Board::Au,
            32,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            DebugTransportChoice::Jtag,
            DebuggerFeatures::all(),
        );
        let byte_delta = estimate_debugger_resources(
            Board::Au,
            32,
            32,
            None,
            1024,
            64,
            FlexibleBufferMode::ByteExact,
            DebugRleMode::Byte,
            DebugTransportChoice::Jtag,
            DebuggerFeatures::all(),
        );
        assert!(base.total_logic_units < pow2_word.total_logic_units);
        assert!(pow2_word.total_logic_units < byte_delta.total_logic_units);
        assert!(base.fits_board());
        assert!(byte_delta.fits_board());
    }

    #[test]
    fn schema_hash_is_deterministic_and_sensitive_to_modes_features_and_signals() {
        let sigs = vec![
            ManifestSignal {
                lucid_path: "ctr.q".into(),
                lsb: 0,
                width: 8,
                radix: Some("unsigned".into()),
                triggerable: true,
            },
            ManifestSignal {
                lucid_path: "led".into(),
                lsb: 8,
                width: 8,
                radix: None,
                triggerable: false,
            },
        ];
        let h1 = DebugManifest::compute_schema_hash(
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            16,
            16,
            8,
            24,
            1024,
            0,
            CAP_PRETRIGGER | CAP_FLEX_POW2 | CAP_RLE_WORD,
            "clk",
            &sigs,
        );
        let h2 = DebugManifest::compute_schema_hash(
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            16,
            16,
            8,
            24,
            1024,
            0,
            CAP_PRETRIGGER | CAP_FLEX_POW2 | CAP_RLE_WORD,
            "clk",
            &sigs,
        );
        assert_eq!(h1, h2);
        let h3 = DebugManifest::compute_schema_hash(
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            16,
            16,
            8,
            24,
            1024,
            0,
            CAP_PRETRIGGER | CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_STREAMING,
            "clk",
            &sigs,
        );
        assert_ne!(h1, h3);
        let mut sigs_trig = sigs.clone();
        sigs_trig[1].triggerable = true;
        let h4 = DebugManifest::compute_schema_hash(
            FlexibleBufferMode::PowerOfTwo,
            DebugRleMode::Word,
            16,
            16,
            16,
            24,
            1024,
            0,
            CAP_PRETRIGGER | CAP_FLEX_POW2 | CAP_RLE_WORD,
            "clk",
            &sigs_trig,
        );
        assert_ne!(h1, h4);
    }

    #[test]
    fn byte_exact_pads_narrow_probes_to_at_least_8_bits() {
        for raw in 1..=7u32 {
            for rle in [DebugRleMode::Off, DebugRleMode::Word, DebugRleMode::Byte] {
                let g = DebuggerGeometry::resolve(
                    Board::Au,
                    raw,
                    Some(raw),
                    256,
                    16,
                    FlexibleBufferMode::ByteExact,
                    rle,
                )
                .unwrap();
                assert_eq!(g.probe_width, 8, "raw={raw}, rle={rle:?}");
                assert_eq!(g.capture_width, 8, "raw={raw}, rle={rle:?}");
                assert_eq!(g.trigger_width, raw, "raw={raw}, rle={rle:?}");
            }
        }
    }

    #[test]
    fn geometry_clamps_minimum_ram_depth_to_32_for_streaming_headroom() {
        for flex in [
            FlexibleBufferMode::None,
            FlexibleBufferMode::PowerOfTwo,
            FlexibleBufferMode::ByteExact,
        ] {
            for rle in [DebugRleMode::Off, DebugRleMode::Word, DebugRleMode::Byte] {
                for requested in [0u32, 8, 16, 17, 32] {
                    let g =
                        DebuggerGeometry::resolve(Board::Au, 128, None, requested, 16, flex, rle)
                            .unwrap();
                    assert_eq!(
                        g.ram_depth, 32,
                        "expected ram_depth=32 for requested={requested}, flex={flex:?}, rle={rle:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn resource_estimator_matches_measured_au_and_cu_builds_and_flags_cu_overflows() {
        // Measured net debugger-only LUT/LC and BRAM/EBR counts from 100 MHz Au/Cu synthesis
        // (total reported logic minus 56 LUTs on Au / 172 LCs on Cu for the LFSR test design).
        let min = DebuggerFeatures::minimal();
        let all = DebuggerFeatures::all();
        let stream_only = DebuggerFeatures {
            streaming: true,
            decimation: false,
            holdoff: false,
        };
        let decim_only = DebuggerFeatures {
            streaming: false,
            decimation: true,
            holdoff: false,
        };
        let holdoff_only = DebuggerFeatures {
            streaming: false,
            decimation: false,
            holdoff: true,
        };

        let cases = [
            // (board, width, trig_w, ram_depth, flex, rle, features, measured_net_logic, expected_bram_x2, fits)
            (
                Board::Au,
                16,
                0,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                715u32,
                1u32,
                true,
            ),
            (
                Board::Au,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                725,
                1,
                true,
            ),
            (
                Board::Au,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                stream_only,
                1291,
                1,
                true,
            ),
            (
                Board::Au,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                decim_only,
                829,
                1,
                true,
            ),
            (
                Board::Au,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                holdoff_only,
                775,
                1,
                true,
            ),
            (
                Board::Au,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                all,
                1417,
                1,
                true,
            ),
            (
                Board::Au,
                128,
                0,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                853,
                8,
                true,
            ),
            (
                Board::Au,
                128,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                1010,
                8,
                true,
            ),
            (
                Board::Au,
                128,
                128,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                1049,
                8,
                true,
            ),
            (
                Board::Au,
                128,
                16,
                1024,
                FlexibleBufferMode::PowerOfTwo,
                DebugRleMode::Word,
                min,
                2371,
                8,
                true,
            ),
            (
                Board::Au,
                128,
                16,
                1024,
                FlexibleBufferMode::ByteExact,
                DebugRleMode::Byte,
                min,
                4180,
                9,
                true,
            ),
            (
                Board::Au,
                128,
                128,
                1024,
                FlexibleBufferMode::ByteExact,
                DebugRleMode::Byte,
                all,
                4799,
                9,
                true,
            ),
            (
                Board::Cu,
                16,
                0,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                1032,
                8,
                true,
            ),
            (
                Board::Cu,
                16,
                8,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                1162,
                8,
                true,
            ),
            (
                Board::Cu,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                1237,
                8,
                true,
            ),
            (
                Board::Cu,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                stream_only,
                2121,
                10,
                true,
            ),
            (
                Board::Cu,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                decim_only,
                1378,
                8,
                true,
            ),
            (
                Board::Cu,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                holdoff_only,
                1357,
                8,
                true,
            ),
            (
                Board::Cu,
                16,
                16,
                1024,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                all,
                2358,
                10,
                true,
            ),
            (
                Board::Cu,
                16,
                16,
                1024,
                FlexibleBufferMode::ByteExact,
                DebugRleMode::Byte,
                min,
                2798,
                16,
                true,
            ),
            (
                Board::Cu,
                128,
                0,
                256,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                1752,
                16,
                true,
            ),
            (
                Board::Cu,
                128,
                16,
                256,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                2287,
                16,
                true,
            ),
            (
                Board::Cu,
                128,
                128,
                256,
                FlexibleBufferMode::None,
                DebugRleMode::Off,
                min,
                3340,
                16,
                true,
            ),
            (
                Board::Cu,
                128,
                16,
                256,
                FlexibleBufferMode::PowerOfTwo,
                DebugRleMode::Word,
                min,
                5732,
                18,
                true,
            ),
            (
                Board::Cu,
                128,
                16,
                256,
                FlexibleBufferMode::ByteExact,
                DebugRleMode::Off,
                min,
                5324,
                16,
                true,
            ),
            (
                Board::Cu,
                128,
                128,
                256,
                FlexibleBufferMode::PowerOfTwo,
                DebugRleMode::Off,
                all,
                6993,
                18,
                true,
            ),
            (
                Board::Cu,
                128,
                16,
                256,
                FlexibleBufferMode::ByteExact,
                DebugRleMode::Byte,
                min,
                9015,
                20,
                false,
            ),
        ];

        for (
            board,
            width,
            trig_w,
            ram_depth,
            flex,
            rle,
            features,
            measured,
            expected_bram_x2,
            expected_fits,
        ) in cases
        {
            let est = estimate_debugger_resources(
                board,
                width,
                trig_w,
                None,
                ram_depth,
                64,
                flex,
                rle,
                DebugTransportChoice::Auto,
                features,
            );
            assert_eq!(
                est.bram_blocks_x2, expected_bram_x2,
                "BRAM mismatch for {board:?} {width}b tw={trig_w} {flex:?}/{rle:?} {features:?}"
            );
            assert_eq!(
                est.fits_board(),
                expected_fits,
                "fits_board mismatch for {board:?} {width}b tw={trig_w} {flex:?}/{rle:?} {features:?} (est={})",
                est.total_logic_units
            );
            let err = est.total_logic_units.abs_diff(measured) as f64 / measured as f64;
            assert!(
                err <= 0.05,
                "estimate {} deviated {:.1}% from measured {} for {board:?} {width}b tw={trig_w} {flex:?}/{rle:?} {features:?}",
                est.total_logic_units,
                err * 100.0,
                measured
            );
        }
    }
}
