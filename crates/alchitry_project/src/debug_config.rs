//! Project-level hardware debugger configuration and bitstream manifest schema.

use std::path::{Path, PathBuf};

use alchitry_boards::{Board, FpgaFamily};
use serde::{Deserialize, Serialize};

/// User-selectable hardware debugger resource/capability profile.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugProfileChoice {
    #[default]
    Auto,
    Simple,
    Balanced,
    Full,
}

/// Concrete synthesized debugger profile after board auto-selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedDebugProfile {
    Simple,
    Balanced,
    Full,
}

impl DebugProfileChoice {
    /// Resolves `Auto` based on board LUT/BRAM capacity:
    /// - Cu / Cu V2 (iCE40HX8K): `Simple`
    /// - Au / Au V2 35T (XC7A35T): `Balanced`
    /// - Au V2 50T / Au+ / Pt V2 (XC7A50T+): `Full`
    pub const fn resolve_for_board(self, board: Board) -> ResolvedDebugProfile {
        match self {
            Self::Simple => ResolvedDebugProfile::Simple,
            Self::Balanced => ResolvedDebugProfile::Balanced,
            Self::Full => ResolvedDebugProfile::Full,
            Self::Auto => match board {
                Board::Cu | Board::CuV2 => ResolvedDebugProfile::Simple,
                Board::Au | Board::AuV2T35 => ResolvedDebugProfile::Balanced,
                Board::AuV2T50 | Board::AuPlus | Board::PtV2T100 | Board::PtV2T200 => {
                    ResolvedDebugProfile::Full
                }
            },
        }
    }
}

impl ResolvedDebugProfile {
    pub const fn core_module_name(self) -> &'static str {
        match self {
            Self::Simple => "dbg_core_simple",
            Self::Balanced => "dbg_core_balanced",
            Self::Full => "dbg_core_full",
        }
    }

    pub const fn profile_id(self) -> u8 {
        match self {
            Self::Simple => 1,
            Self::Balanced => 2,
            Self::Full => 3,
        }
    }

    /// Computes the recommended internal BRAM word width for this profile & FPGA family.
    pub const fn recommended_ram_width(self, family: FpgaFamily, capture_width: u32) -> u32 {
        match self {
            Self::Simple => capture_width,
            Self::Balanced => {
                let tag = match family {
                    FpgaFamily::Artix7 => 8,
                    FpgaFamily::Ice40 => 16,
                };
                capture_width.next_power_of_two() + tag
            }
            Self::Full => match family {
                FpgaFamily::Artix7 => {
                    if capture_width <= 32 {
                        36
                    } else if capture_width <= 64 {
                        72
                    } else {
                        144
                    }
                }
                FpgaFamily::Ice40 => {
                    let min_w = capture_width + 4;
                    min_w.div_ceil(16) * 16
                }
            },
        }
    }
}

/// Transport adapter selection for the hardware debugger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugTransportChoice {
    #[default]
    Auto,
    Jtag,
    Uart,
    Spi,
    Ft,
}

impl DebugTransportChoice {
    pub const fn resolve_for_board(self, board: Board) -> Self {
        match self {
            Self::Auto => match board.family() {
                FpgaFamily::Artix7 => Self::Jtag,
                FpgaFamily::Ice40 => Self::Uart,
            },
            other => other,
        }
    }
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
    pub profile: DebugProfileChoice,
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
            profile: DebugProfileChoice::Auto,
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
    /// Sibling JSON file path (`<project_dir>/debug.json`) for storing debug probe selections.
    pub fn sidecar_path(alp_path: &Path) -> PathBuf {
        alp_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("debug.json")
    }

    pub fn load_sidecar(alp_path: &Path) -> Option<Self> {
        let path = Self::sidecar_path(alp_path);
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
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
}

/// Build-time manifest emitted alongside the bitstream so the host IDE verifies
/// `schema_hash` against the Discovery ROM and maps bit slices back to Lucid names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebugManifest {
    pub schema_hash: u64,
    pub board: String,
    pub profile: ResolvedDebugProfile,
    pub transport: DebugTransportChoice,
    pub probe_width: u32,
    pub capture_width: u32,
    pub ram_width: u32,
    pub ram_depth: u32,
    pub page_words: u32,
    pub jtag_chain: u8,
    pub clock_signal: String,
    pub clock_freq_hz: u64,
    pub signals: Vec<ManifestSignal>,
}

impl DebugManifest {
    /// Deterministic 64-bit FNV-1a schema hash over the manifest geometry and signals.
    pub fn compute_schema_hash(
        profile: ResolvedDebugProfile,
        probe_width: u32,
        capture_width: u32,
        ram_width: u32,
        ram_depth: u32,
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
        mix(&[profile.profile_id()]);
        mix(&probe_width.to_le_bytes());
        mix(&capture_width.to_le_bytes());
        mix(&ram_width.to_le_bytes());
        mix(&ram_depth.to_le_bytes());
        mix(clock_signal.as_bytes());
        for sig in signals {
            mix(sig.lucid_path.as_bytes());
            mix(&sig.lsb.to_le_bytes());
            mix(&sig.width.to_le_bytes());
        }
        h
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_profile_matches_board_family_and_capacity() {
        assert_eq!(
            DebugProfileChoice::Auto.resolve_for_board(Board::Cu),
            ResolvedDebugProfile::Simple
        );
        assert_eq!(
            DebugProfileChoice::Auto.resolve_for_board(Board::Au),
            ResolvedDebugProfile::Balanced
        );
        assert_eq!(
            DebugProfileChoice::Auto.resolve_for_board(Board::PtV2T200),
            ResolvedDebugProfile::Full
        );
    }

    #[test]
    fn schema_hash_is_deterministic_and_sensitive_to_signal_changes() {
        let sigs = vec![
            ManifestSignal {
                lucid_path: "ctr.q".into(),
                lsb: 0,
                width: 8,
                radix: Some("unsigned".into()),
            },
            ManifestSignal {
                lucid_path: "led".into(),
                lsb: 8,
                width: 8,
                radix: None,
            },
        ];
        let h1 = DebugManifest::compute_schema_hash(
            ResolvedDebugProfile::Balanced,
            16,
            16,
            24,
            1024,
            "clk",
            &sigs,
        );
        let h2 = DebugManifest::compute_schema_hash(
            ResolvedDebugProfile::Balanced,
            16,
            16,
            24,
            1024,
            "clk",
            &sigs,
        );
        assert_eq!(h1, h2);
        let mut sigs2 = sigs;
        sigs2[1].width = 4;
        let h3 = DebugManifest::compute_schema_hash(
            ResolvedDebugProfile::Balanced,
            12,
            12,
            24,
            1024,
            "clk",
            &sigs2,
        );
        assert_ne!(h1, h3);
    }
}
