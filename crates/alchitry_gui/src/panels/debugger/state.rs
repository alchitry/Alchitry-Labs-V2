#![allow(dead_code)]

//! State model, live capture-depth calculator, and waveform builder for the
//! Hardware Debugger GUI panel.

use std::sync::Arc;

use alchitry_interface::debugger::{
    CAP_ADV_TRIGGER, CAP_BIT_EXACT, CAP_BITSTREAM_RLE, CAP_COMPACTOR, CAP_POW2_PACK, CAP_STREAMING,
    CAP_WORD_RLE, CoreInfo, DebugProfile, DecodedCapture, TriggerRule,
};
use alchitry_project::{DebugManifest, ManifestSignal};
use alchitry_waveform::{HardwareSignalSpec, LoadedWaveform, OverflowGap, ValueRadix};

/// Runtime per-signal UI configuration row in the Hardware Debugger panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalRowState {
    pub lucid_path: String,
    pub lsb: u32,
    pub width: u32,
    pub enabled: bool,
    pub trigger_rule: TriggerRule,
    pub radix: ValueRadix,
}

/// Pure UI/session state for the Hardware Debugger panel (independently testable).
#[derive(Clone, Debug)]
pub struct HardwareDebuggerState {
    pub connected_info: Option<CoreInfo>,
    pub manifest: Option<DebugManifest>,
    pub schema_mismatch: bool,
    pub rows: Vec<SignalRowState>,
    pub pre_trigger_percent: u8,
    pub holdoff_count: u16,
    pub decim_div: u32,
    pub rle_enabled: bool,
    pub delta_enabled: bool,
    pub streaming_mode: bool,
    pub status_message: String,
    pub last_waveform: Option<Arc<LoadedWaveform>>,
}

impl Default for HardwareDebuggerState {
    fn default() -> Self {
        Self {
            connected_info: None,
            manifest: None,
            schema_mismatch: false,
            rows: Vec::new(),
            pre_trigger_percent: 25,
            holdoff_count: 0,
            decim_div: 0,
            rle_enabled: true,
            delta_enabled: false,
            streaming_mode: false,
            status_message: "Not connected — load a debug-instrumented bitstream and connect."
                .to_owned(),
            last_waveform: None,
        }
    }
}

impl HardwareDebuggerState {
    /// Attaches a hardware `CoreInfo` (from Discovery ROM) and optional build
    /// `DebugManifest`, verifying `schema_hash` and populating signal rows.
    pub fn attach(&mut self, info: CoreInfo, manifest: Option<DebugManifest>) {
        self.schema_mismatch = manifest
            .as_ref()
            .is_some_and(|m| m.schema_hash != info.schema_hash);

        self.rows = if let Some(ref m) = manifest {
            m.signals
                .iter()
                .map(|s| SignalRowState {
                    lucid_path: s.lucid_path.clone(),
                    lsb: s.lsb,
                    width: s.width,
                    enabled: true,
                    trigger_rule: TriggerRule::DontCare,
                    radix: parse_radix(s.radix.as_deref()),
                })
                .collect()
        } else {
            (0..u32::from(info.probe_width))
                .map(|bit| SignalRowState {
                    lucid_path: format!("probe[{bit}]"),
                    lsb: bit,
                    width: 1,
                    enabled: true,
                    trigger_rule: TriggerRule::DontCare,
                    radix: ValueRadix::Binary,
                })
                .collect()
        };

        self.rle_enabled = info.has_cap(CAP_WORD_RLE) || info.has_cap(CAP_BITSTREAM_RLE);
        self.status_message = if self.schema_mismatch {
            format!(
                "Warning: bitstream schema 0x{:016X} does not match build manifest!",
                info.schema_hash
            )
        } else {
            format!(
                "Connected ({:?}, {} probe bits, {} BRAM words)",
                info.profile, info.probe_width, info.ram_depth
            )
        };
        self.connected_info = Some(info);
        self.manifest = manifest;
    }

    pub fn supports_signal_masking(&self) -> bool {
        self.connected_info
            .as_ref()
            .is_some_and(|info| info.has_cap(CAP_COMPACTOR))
    }

    pub fn supports_rle(&self) -> bool {
        self.connected_info
            .as_ref()
            .is_some_and(|info| info.has_cap(CAP_WORD_RLE) || info.has_cap(CAP_BITSTREAM_RLE))
    }

    pub fn supports_streaming(&self) -> bool {
        self.connected_info
            .as_ref()
            .is_some_and(|info| info.has_cap(CAP_STREAMING))
    }

    pub fn supports_adv_trigger(&self) -> bool {
        self.connected_info
            .as_ref()
            .is_some_and(|info| info.has_cap(CAP_ADV_TRIGGER))
    }

    /// Toggles signal capture enablement (ignored in `Simple` mode where all signals are captured).
    pub fn toggle_signal_enabled(&mut self, index: usize) {
        if !self.supports_signal_masking() {
            return;
        }
        if let Some(row) = self.rows.get_mut(index) {
            row.enabled = !row.enabled;
        }
    }

    /// Cycles the per-signal trigger rule (`X -> 0 -> 1 -> Rise -> Fall -> Any -> X`).
    pub fn cycle_trigger_rule(&mut self, index: usize) {
        if let Some(row) = self.rows.get_mut(index) {
            row.trigger_rule = match row.trigger_rule {
                TriggerRule::DontCare => TriggerRule::Low,
                TriggerRule::Low => TriggerRule::High,
                TriggerRule::High => TriggerRule::Rising,
                TriggerRule::Rising => TriggerRule::Falling,
                TriggerRule::Falling => TriggerRule::AnyEdge,
                TriggerRule::AnyEdge => TriggerRule::DontCare,
            };
        }
    }

    /// Number of individual probe bits currently enabled for capture.
    pub fn enabled_bit_count(&self) -> usize {
        if !self.supports_signal_masking() {
            return self
                .connected_info
                .as_ref()
                .map_or(0, |i| usize::from(i.probe_width));
        }
        self.rows
            .iter()
            .filter(|r| r.enabled)
            .map(|r| r.width as usize)
            .sum()
    }

    /// Builds the per-bit `enable_mask` vector of length `PROBE_WIDTH`.
    pub fn build_enable_mask(&self) -> Vec<bool> {
        let probe_w = self
            .connected_info
            .as_ref()
            .map_or(0, |i| usize::from(i.probe_width));
        if !self.supports_signal_masking() {
            return vec![true; probe_w];
        }
        let mut mask = vec![false; probe_w];
        for row in &self.rows {
            if row.enabled {
                for bit in row.lsb..(row.lsb + row.width) {
                    if let Some(slot) = mask.get_mut(bit as usize) {
                        *slot = true;
                    }
                }
            }
        }
        mask
    }

    /// Builds the per-bit `TriggerRule` vector of length `PROBE_WIDTH`.
    pub fn build_trigger_rules(&self) -> Vec<TriggerRule> {
        let probe_w = self
            .connected_info
            .as_ref()
            .map_or(0, |i| usize::from(i.probe_width));
        let mut rules = vec![TriggerRule::DontCare; probe_w];
        for row in &self.rows {
            if row.trigger_rule != TriggerRule::DontCare {
                for bit in row.lsb..(row.lsb + row.width) {
                    if let Some(slot) = rules.get_mut(bit as usize) {
                        *slot = row.trigger_rule;
                    }
                }
            }
        }
        rules
    }

    /// Calculates the live uncompressed sample depth given the active profile and
    /// enabled signal subset (exact for `Simple`, power-of-2 steps for `Balanced`,
    /// and smooth bit-exact division for `Full`).
    pub fn effective_uncompressed_depth(&self) -> usize {
        let Some(ref info) = self.connected_info else {
            return 0;
        };
        let depth = usize::from(info.ram_depth);
        let probe_w = usize::from(info.probe_width).max(1);
        let k = self.enabled_bit_count();
        if k == 0 {
            return 0;
        }
        if info.has_cap(CAP_BIT_EXACT) || info.profile == DebugProfile::Full {
            let total_bits = depth * usize::from(info.ram_width);
            total_bits / k
        } else if info.has_cap(CAP_POW2_PACK) || info.profile == DebugProfile::Balanced {
            let k_pow2 = k.next_power_of_two().min(probe_w);
            depth * (probe_w / k_pow2)
        } else {
            depth
        }
    }

    /// Computes `post_trigger_words` from `pre_trigger_percent` (0..=100).
    pub fn post_trigger_words(&self) -> u16 {
        let Some(ref info) = self.connected_info else {
            return 0;
        };
        let max_post = info.ram_depth.saturating_sub(1);
        let pre_pct = u32::from(self.pre_trigger_percent.min(100));
        let post_pct = 100 - pre_pct;
        ((u32::from(max_post) * post_pct) / 100) as u16
    }

    /// Converts a decoded hardware capture into a [`LoadedWaveform`] and caches it.
    pub fn apply_decoded_capture(&mut self, capture: &DecodedCapture) -> Arc<LoadedWaveform> {
        let freq_hz = self
            .manifest
            .as_ref()
            .map_or(100_000_000, |m| m.clock_freq_hz.max(1));
        let period_ps = (1_000_000_000_000u64 / freq_hz)
            .saturating_mul(u64::from(self.decim_div) + 1)
            .max(1);

        let specs: Vec<HardwareSignalSpec> = self
            .rows
            .iter()
            .filter(|r| !self.supports_signal_masking() || r.enabled)
            .map(|r| HardwareSignalSpec {
                name: r
                    .lucid_path
                    .rsplit('.')
                    .next()
                    .unwrap_or(&r.lucid_path)
                    .to_owned(),
                full_path: r.lucid_path.clone(),
                lsb: r.lsb as usize,
                width: r.width,
                signed: false,
                default_radix: r.radix,
            })
            .collect();

        let sample_slices: Vec<(u64, &[u32])> = capture
            .samples
            .iter()
            .map(|s| (s.cycle, s.words.as_slice()))
            .collect();

        let trigger_cycle = capture
            .trigger_index
            .and_then(|idx| capture.samples.get(idx).map(|s| s.cycle));

        let overflow_gaps = if capture.dropped_cycles > 0 {
            let end_ps = (capture.samples.len() as u64).saturating_mul(period_ps);
            vec![OverflowGap {
                start_time_ps: end_ps.saturating_sub(period_ps),
                end_time_ps: end_ps,
                dropped_cycles: capture.dropped_cycles,
            }]
        } else {
            Vec::new()
        };

        let wave = Arc::new(LoadedWaveform::from_hardware_capture(
            &specs,
            &sample_slices,
            period_ps,
            trigger_cycle,
            overflow_gaps,
        ));
        self.last_waveform = Some(wave.clone());
        self.status_message = format!(
            "Captured {} samples{}",
            capture.samples.len(),
            if capture.dropped_cycles > 0 {
                format!(" ({} dropped)", capture.dropped_cycles)
            } else {
                String::new()
            }
        );
        wave
    }
}

fn parse_radix(name: Option<&str>) -> ValueRadix {
    match name.unwrap_or("hex") {
        "unsigned" | "uint" | "dec" => ValueRadix::UnsignedDec,
        "signed" | "int" => ValueRadix::SignedDec,
        "binary" | "bin" => ValueRadix::Binary,
        "ascii" => ValueRadix::Ascii,
        "analog" => ValueRadix::Analog,
        _ => ValueRadix::Hex,
    }
}

/// Helper to build a quick manifest from `(path, width)` pairs for UI/testing.
pub fn manifest_signals_from_specs(specs: &[(&str, u32)]) -> Vec<ManifestSignal> {
    let mut lsb = 0u32;
    specs
        .iter()
        .map(|&(path, width)| {
            let sig = ManifestSignal {
                lucid_path: path.to_owned(),
                lsb,
                width,
                radix: None,
            };
            lsb += width;
            sig
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use alchitry_interface::debugger::{
        CAP_BIT_EXACT, CAP_COMPACTOR, CAP_POW2_PACK, CAP_PRETRIGGER, CAP_STREAMING, DecodedSample,
    };

    use super::*;

    fn make_info(
        profile: DebugProfile,
        probe_w: u16,
        ram_w: u8,
        depth: u16,
        caps: u32,
    ) -> CoreInfo {
        CoreInfo {
            protocol_version: 1,
            schema_hash: 0xABCD,
            profile,
            probe_width: probe_w,
            capture_width: probe_w,
            ram_width: ram_w,
            ram_depth: depth,
            page_words: if profile == DebugProfile::Full { 16 } else { 0 },
            capabilities: caps,
        }
    }

    #[test]
    fn live_depth_scales_correctly_for_simple_balanced_and_full() {
        let mut st = HardwareDebuggerState::default();

        // Simple: always fixed depth
        st.attach(
            make_info(
                DebugProfile::Simple,
                16,
                16,
                1024,
                CAP_STREAMING | CAP_PRETRIGGER,
            ),
            None,
        );
        assert_eq!(st.effective_uncompressed_depth(), 1024);
        st.toggle_signal_enabled(0); // locked in Simple
        assert_eq!(st.effective_uncompressed_depth(), 1024);

        // Balanced: power-of-2 scaling (16-bit -> 1 bit = 16x, 2 bits = 8x, 3 bits -> bucket 4 = 4x)
        st.attach(
            make_info(
                DebugProfile::Balanced,
                16,
                24,
                1024,
                CAP_COMPACTOR | CAP_POW2_PACK | CAP_STREAMING,
            ),
            None,
        );
        for i in 1..16 {
            st.toggle_signal_enabled(i);
        }
        assert_eq!(st.enabled_bit_count(), 1);
        assert_eq!(st.effective_uncompressed_depth(), 16_384);
        st.toggle_signal_enabled(1);
        assert_eq!(st.enabled_bit_count(), 2);
        assert_eq!(st.effective_uncompressed_depth(), 8_192);
        st.toggle_signal_enabled(2);
        assert_eq!(st.enabled_bit_count(), 3);
        assert_eq!(st.effective_uncompressed_depth(), 4_096);

        // Full: exact bit-level division (64 words * 32b = 2048 bits -> 2b = 1024, 1b = 2048, 3b = 682)
        st.attach(
            make_info(
                DebugProfile::Full,
                16,
                32,
                64,
                CAP_COMPACTOR | CAP_BIT_EXACT | CAP_STREAMING,
            ),
            None,
        );
        for i in 2..16 {
            st.toggle_signal_enabled(i);
        }
        assert_eq!(st.enabled_bit_count(), 2);
        assert_eq!(st.effective_uncompressed_depth(), 1024);
        st.toggle_signal_enabled(1);
        assert_eq!(st.enabled_bit_count(), 1);
        assert_eq!(st.effective_uncompressed_depth(), 2048);
        st.toggle_signal_enabled(1);
        st.toggle_signal_enabled(2);
        assert_eq!(st.enabled_bit_count(), 3);
        assert_eq!(st.effective_uncompressed_depth(), 682);
    }

    #[test]
    fn converts_decoded_capture_into_loaded_waveform_with_trigger_marker() {
        let mut st = HardwareDebuggerState::default();
        st.attach(
            make_info(DebugProfile::Simple, 8, 8, 64, CAP_STREAMING),
            None,
        );
        let cap = DecodedCapture {
            probe_width: 8,
            samples: vec![
                DecodedSample {
                    cycle: 10,
                    words: vec![0x01],
                },
                DecodedSample {
                    cycle: 11,
                    words: vec![0x02],
                },
                DecodedSample {
                    cycle: 12,
                    words: vec![0x02],
                },
            ],
            trigger_index: Some(1),
            total_samples: 13,
            wrapped: false,
            dropped_cycles: 0,
        };
        let wave = st.apply_decoded_capture(&cap);
        assert_eq!(wave.groups.len(), 1);
        assert_eq!(wave.groups[0].signals.len(), 8);
        assert_eq!(
            wave.trigger_marker.as_ref().map(|m| m.time_ps),
            Some(10_000)
        );
    }
}
