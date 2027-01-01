#![allow(dead_code)]

//! State model, live capture-depth calculator, and waveform builder for the
//! Hardware Debugger GUI panel.

use std::{collections::HashMap, sync::Arc};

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
    /// Per-bit hardware trigger rules (`len() == width.max(1)`), indexed by bit offset (`0..width`).
    pub bit_triggers: Vec<TriggerRule>,
    /// Base value display radix (`Hex`, `UnsignedDec` shown as "Dec", `Binary`, `Ascii`).
    pub radix: ValueRadix,
    /// Independent signed two's-complement interpretation (affects `Dec` and `Analog` waveform).
    pub signed: bool,
    /// Independent analog waveform plot toggle (decoupled from the value-column radix).
    pub analog: bool,
}

impl SignalRowState {
    pub fn effective_value_radix(&self) -> ValueRadix {
        if self.radix == ValueRadix::UnsignedDec && self.signed {
            ValueRadix::SignedDec
        } else {
            self.radix
        }
    }

    pub fn effective_canvas_radix(&self) -> ValueRadix {
        if self.analog && self.width > 1 {
            ValueRadix::Analog
        } else {
            self.effective_value_radix()
        }
    }

    pub fn bit_trigger(&self, bit: usize) -> TriggerRule {
        self.bit_triggers
            .get(bit)
            .copied()
            .unwrap_or(TriggerRule::DontCare)
    }

    pub fn has_active_trigger(&self) -> bool {
        self.bit_triggers
            .iter()
            .any(|&rule| rule != TriggerRule::DontCare)
    }

    pub fn active_trigger_count(&self) -> usize {
        self.bit_triggers
            .iter()
            .filter(|&&rule| rule != TriggerRule::DontCare)
            .count()
    }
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
    /// Cached `full_path -> (group_idx, signal_idx)` lookup for `last_waveform` so
    /// per-frame capture rendering resolves signals in O(1).
    waveform_signal_index: HashMap<String, (usize, usize)>,
    /// Whether `last_waveform` was built in cycle mode (unknown clock frequency)
    /// rather than picosecond wall-clock time. Stored alongside `last_waveform` so
    /// subsequent manifest reloads never reinterpret a captured waveform's x-axis units.
    pub last_waveform_cycle_mode: bool,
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
            waveform_signal_index: HashMap::new(),
            last_waveform_cycle_mode: false,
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

        let max_capture_bits = if info.has_cap(CAP_COMPACTOR) {
            u32::from(info.capture_width).max(1)
        } else {
            u32::from(info.probe_width).max(1)
        };
        let mut used_bits = 0u32;

        self.rows = if let Some(ref m) = manifest {
            m.signals
                .iter()
                .map(|s| {
                    let enable = used_bits + s.width <= max_capture_bits;
                    if enable {
                        used_bits += s.width;
                    }
                    let (radix, signed, analog) = parse_radix_flags(s.radix.as_deref());
                    SignalRowState {
                        lucid_path: s.lucid_path.clone(),
                        lsb: s.lsb,
                        width: s.width,
                        enabled: enable,
                        bit_triggers: vec![TriggerRule::DontCare; s.width.max(1) as usize],
                        radix,
                        signed,
                        analog: analog && s.width > 1,
                    }
                })
                .collect()
        } else {
            (0..u32::from(info.probe_width))
                .map(|bit| {
                    let enable = used_bits < max_capture_bits;
                    if enable {
                        used_bits += 1;
                    }
                    SignalRowState {
                        lucid_path: format!("probe[{bit}]"),
                        lsb: bit,
                        width: 1,
                        enabled: enable,
                        bit_triggers: vec![TriggerRule::DontCare],
                        radix: ValueRadix::Binary,
                        signed: false,
                        analog: false,
                    }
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

    /// Loads a build manifest for offline preview before connecting to a board.
    pub fn load_manifest_preview(&mut self, manifest: DebugManifest) {
        if self.connected_info.is_some() {
            self.schema_mismatch = self
                .connected_info
                .as_ref()
                .is_some_and(|info| info.schema_hash != manifest.schema_hash);
            self.manifest = Some(manifest);
            return;
        }
        self.rows = manifest
            .signals
            .iter()
            .map(|s| {
                let (radix, signed, analog) = parse_radix_flags(s.radix.as_deref());
                SignalRowState {
                    lucid_path: s.lucid_path.clone(),
                    lsb: s.lsb,
                    width: s.width,
                    enabled: true,
                    bit_triggers: vec![TriggerRule::DontCare; s.width.max(1) as usize],
                    radix,
                    signed,
                    analog: analog && s.width > 1,
                }
            })
            .collect();
        self.schema_mismatch = false;
        self.status_message = format!(
            "Manifest ready ({:?}, {} probe bits, {} BRAM words) — connect board to capture.",
            manifest.profile, manifest.probe_width, manifest.ram_depth
        );
        self.manifest = Some(manifest);
    }

    /// Clears live board connection state while preserving manifest rows if present.
    pub fn disconnect(&mut self, reason: Option<&str>) {
        self.connected_info = None;
        self.schema_mismatch = false;
        self.status_message = reason
            .map(str::to_owned)
            .unwrap_or_else(|| "Disconnected.".to_owned());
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

    /// Toggles signal capture enablement (ignored in `Simple` mode, and enforces
    /// `1 <= enabled_bit_count <= capture_width` when signal masking is supported).
    pub fn toggle_signal_enabled(&mut self, index: usize) {
        if !self.supports_signal_masking() {
            return;
        }
        let max_cap = self
            .connected_info
            .as_ref()
            .map_or(usize::MAX, |i| usize::from(i.capture_width).max(1));
        let cur_bits = self.enabled_bit_count();
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        let w = row.width as usize;
        if row.enabled {
            if cur_bits <= w {
                return;
            }
            row.enabled = false;
        } else {
            if cur_bits + w > max_cap {
                return;
            }
            row.enabled = true;
        }
    }

    /// Cycles the trigger rule for a specific bit (`0..row.width`) on row `index`
    /// (`— -> 0 -> 1 -> ↑ -> ↓ -> ↕ -> —`).
    pub fn cycle_bit_trigger_rule(&mut self, index: usize, bit: usize) {
        if let Some(row) = self.rows.get_mut(index)
            && let Some(rule) = row.bit_triggers.get_mut(bit)
        {
            *rule = next_trigger_rule(*rule);
        }
    }

    /// Cycles the trigger rule on a 1-bit signal row.
    pub fn cycle_trigger_rule(&mut self, index: usize) {
        self.cycle_bit_trigger_rule(index, 0);
    }

    /// Sets the per-signal base value radix (`Hex`, `UnsignedDec` ("Dec"), `Binary`, `Ascii`).
    pub fn set_signal_radix(&mut self, index: usize, radix: ValueRadix) {
        if let Some(row) = self.rows.get_mut(index) {
            match radix {
                ValueRadix::SignedDec => {
                    row.radix = ValueRadix::UnsignedDec;
                    row.signed = true;
                }
                ValueRadix::Analog => {
                    row.analog = true;
                }
                other => {
                    row.radix = other;
                }
            }
        }
    }

    /// Toggles independent signed interpretation for a multi-bit signal.
    pub fn toggle_signal_signed(&mut self, index: usize) {
        if let Some(row) = self.rows.get_mut(index)
            && row.width > 1
        {
            row.signed = !row.signed;
        }
    }

    /// Toggles independent analog waveform rendering for a multi-bit signal.
    pub fn toggle_signal_analog(&mut self, index: usize) {
        if let Some(row) = self.rows.get_mut(index)
            && row.width > 1
        {
            row.analog = !row.analog;
        }
    }

    /// Clears all active per-bit trigger rules back to `DontCare`.
    pub fn clear_all_triggers(&mut self) {
        for row in &mut self.rows {
            row.bit_triggers.fill(TriggerRule::DontCare);
        }
    }

    /// Returns true if any bit of any signal row has an active trigger rule.
    pub fn has_any_trigger(&self) -> bool {
        self.rows.iter().any(SignalRowState::has_active_trigger)
    }

    /// Cycles the per-signal base value radix.
    pub fn cycle_signal_radix(&mut self, index: usize) {
        if let Some(row) = self.rows.get_mut(index) {
            row.radix = match row.radix {
                ValueRadix::Hex => ValueRadix::UnsignedDec,
                ValueRadix::UnsignedDec | ValueRadix::SignedDec => ValueRadix::Binary,
                ValueRadix::Binary => ValueRadix::Ascii,
                ValueRadix::Ascii | ValueRadix::Analog | ValueRadix::Enum => ValueRadix::Hex,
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
    ///
    /// Every individual bit of a signal has its own independent 3-bit hardware
    /// trigger rule (`DontCare`, `Low`, `High`, `Rising`, `Falling`, `AnyEdge`).
    pub fn build_trigger_rules(&self) -> Vec<TriggerRule> {
        let probe_w = self
            .connected_info
            .as_ref()
            .map_or(0, |i| usize::from(i.probe_width));
        let mut rules = vec![TriggerRule::DontCare; probe_w];
        for row in &self.rows {
            for (bit_offset, &rule) in row.bit_triggers.iter().enumerate() {
                if rule != TriggerRule::DontCare
                    && let Some(slot) = rules.get_mut(row.lsb as usize + bit_offset)
                {
                    *slot = rule;
                }
            }
        }
        rules
    }

    /// Calculates the live uncompressed sample depth given the active profile and
    /// enabled signal subset (exact for `Simple`, power-of-2 steps for `Balanced`,
    /// and bit-exact / paged-keyframe division for `Full`).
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
            let ram_w = usize::from(info.ram_width);
            if self.rle_enabled && info.page_words > 0 {
                let page_w = usize::from(info.page_words);
                let page_bits = page_w * ram_w;
                let kf_bits = 20 + k;
                let samples_per_page = if page_bits < kf_bits {
                    0
                } else {
                    1 + (page_bits - kf_bits) / (1 + k)
                };
                let full_pages = depth / page_w;
                let rem_bits = (depth % page_w) * ram_w;
                let rem_samples = if rem_bits < kf_bits {
                    0
                } else {
                    1 + (rem_bits - kf_bits) / (1 + k)
                };
                full_pages * samples_per_page + rem_samples
            } else {
                (depth * ram_w) / k
            }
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

    /// Looks up a captured waveform signal by its full Lucid path.
    pub fn wave_signal(&self, lucid_path: &str) -> Option<&alchitry_waveform::WaveSignal> {
        let wave = self.last_waveform.as_ref()?;
        if let Some(&(g_idx, s_idx)) = self.waveform_signal_index.get(lucid_path)
            && let Some(sig) = wave.groups.get(g_idx).and_then(|g| g.signals.get(s_idx))
            && sig.full_path == lucid_path
        {
            return Some(sig);
        }
        wave.groups
            .iter()
            .flat_map(|group| group.signals.iter())
            .find(|sig| sig.full_path == lucid_path)
    }

    fn rebuild_waveform_signal_index(&mut self, wave: &LoadedWaveform) {
        let total: usize = wave.groups.iter().map(|g| g.signals.len()).sum();
        let same_shape = self.waveform_signal_index.len() == total
            && wave.groups.iter().enumerate().all(|(g_idx, group)| {
                group.signals.iter().enumerate().all(|(s_idx, sig)| {
                    self.waveform_signal_index.get(&sig.full_path) == Some(&(g_idx, s_idx))
                })
            });
        if same_shape {
            return;
        }
        self.waveform_signal_index.clear();
        self.waveform_signal_index.reserve(total);
        for (g_idx, group) in wave.groups.iter().enumerate() {
            for (s_idx, sig) in group.signals.iter().enumerate() {
                self.waveform_signal_index
                    .insert(sig.full_path.clone(), (g_idx, s_idx));
            }
        }
    }

    /// Formats the captured signal value at `time_ps` using the given display radix and sign flag.
    pub fn formatted_value_at(
        &self,
        lucid_path: &str,
        time_ps: u64,
        radix: ValueRadix,
        signed: bool,
    ) -> Option<String> {
        let sig = self.wave_signal(lucid_path)?;
        let val = sig.value_at(time_ps)?;
        Some(val.format(radix, signed))
    }

    /// Returns the known capture clock frequency in Hz from the build manifest, if any.
    pub fn clock_freq_hz(&self) -> Option<u64> {
        self.manifest
            .as_ref()
            .and_then(|m| m.clock_freq_hz)
            .filter(|&hz| hz > 0)
    }

    /// Returns `true` when no valid clock frequency is known and waveforms fall back to
    /// displaying sample cycles instead of wall-clock time.
    pub fn is_cycle_mode(&self) -> bool {
        self.clock_freq_hz().is_none()
    }

    /// Returns the effective sample period in picoseconds (or cycle stride in cycle mode).
    pub fn sample_period_ps(&self) -> u64 {
        if let Some(freq_hz) = self.clock_freq_hz() {
            ((1_000_000_000_000u128 * (u128::from(self.decim_div) + 1)) / u128::from(freq_hz))
                .max(1)
                .min(u128::from(u64::MAX)) as u64
        } else {
            // Unknown clock frequency: represent waveform x-axis directly in clock cycles.
            u64::from(self.decim_div).saturating_add(1)
        }
    }

    /// Builds [`HardwareSignalSpec`] metadata for all active probe rows so background
    /// streaming workers can construct [`LoadedWaveform`] snapshots completely off-thread.
    pub fn build_hardware_signal_specs(&self) -> Vec<HardwareSignalSpec> {
        self.rows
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
                signed: r.signed,
                default_radix: r.effective_canvas_radix(),
            })
            .collect()
    }

    /// Installs a pre-built [`LoadedWaveform`] produced off-thread in O(1) without
    /// rebuilding transitions or allocating strings on the UI thread.
    pub fn apply_prebuilt_waveform(
        &mut self,
        waveform: Arc<LoadedWaveform>,
        cycle_mode: bool,
        captured_samples: u64,
        dropped_cycles: u32,
    ) {
        self.rebuild_waveform_signal_index(&waveform);
        self.last_waveform = Some(waveform);
        self.last_waveform_cycle_mode = cycle_mode;
        self.status_message = format!(
            "Captured {} samples{}",
            captured_samples,
            if dropped_cycles > 0 {
                format!(" ({dropped_cycles} dropped)")
            } else {
                String::new()
            }
        );
    }

    /// Converts a decoded hardware capture into a [`LoadedWaveform`] and caches it.
    pub fn apply_decoded_capture(&mut self, capture: &DecodedCapture) -> Arc<LoadedWaveform> {
        let cycle_mode = self.is_cycle_mode();
        let period_ps = self.sample_period_ps();
        let specs = self.build_hardware_signal_specs();

        let sample_slices: Vec<(u64, &[u32])> = capture
            .samples
            .iter()
            .map(|s| (s.cycle, s.words.as_slice()))
            .collect();

        let trigger_cycle = capture
            .trigger_index
            .and_then(|idx| capture.samples.get(idx).map(|s| s.cycle));

        let overflow_gaps = if capture.dropped_cycles > 0 {
            let end_ps = if let (Some(first), Some(last)) = (
                capture.samples.iter().map(|s| s.cycle).min(),
                capture.samples.iter().map(|s| s.cycle).max(),
            ) {
                last.saturating_sub(first)
                    .saturating_add(1)
                    .saturating_mul(period_ps)
            } else {
                period_ps
            };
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
        self.apply_prebuilt_waveform(
            wave.clone(),
            cycle_mode,
            capture.captured_cycle_count(),
            capture.dropped_cycles,
        );
        wave
    }
}

fn next_trigger_rule(rule: TriggerRule) -> TriggerRule {
    match rule {
        TriggerRule::DontCare => TriggerRule::Low,
        TriggerRule::Low => TriggerRule::High,
        TriggerRule::High => TriggerRule::Rising,
        TriggerRule::Rising => TriggerRule::Falling,
        TriggerRule::Falling => TriggerRule::AnyEdge,
        TriggerRule::AnyEdge => TriggerRule::DontCare,
    }
}

fn parse_radix_flags(name: Option<&str>) -> (ValueRadix, bool, bool) {
    match name.unwrap_or("hex") {
        "unsigned" | "uint" | "dec" => (ValueRadix::UnsignedDec, false, false),
        "signed" | "int" => (ValueRadix::UnsignedDec, true, false),
        "binary" | "bin" => (ValueRadix::Binary, false, false),
        "ascii" => (ValueRadix::Ascii, false, false),
        "analog" => (ValueRadix::UnsignedDec, false, true),
        "enum" => (ValueRadix::Enum, false, false),
        _ => (ValueRadix::Hex, false, false),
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
        assert!(st.is_cycle_mode());
        assert_eq!(wave.groups.len(), 1);
        assert_eq!(wave.groups[0].signals.len(), 8);
        assert_eq!(wave.trigger_marker.as_ref().map(|m| m.time_ps), Some(1));
    }

    #[test]
    fn enforces_capture_width_and_nonzero_mask_and_multibit_edge_trigger_and_signed_waveform() {
        use alchitry_interface::debugger::{CAP_BITSTREAM_RLE, compute_compactor_routing};

        // 1. Decoupled Full core (probe_width = 32 > capture_width = 16):
        //    attach() must not enable > 16 bits, and toggle_signal_enabled must keep 1 <= enabled <= 16.
        let mut st = HardwareDebuggerState::default();
        let decoupled_info = CoreInfo {
            protocol_version: 1,
            schema_hash: 0x1234,
            profile: DebugProfile::Full,
            probe_width: 32,
            capture_width: 16,
            ram_width: 36,
            ram_depth: 64,
            page_words: 16,
            capabilities: CAP_COMPACTOR | CAP_BIT_EXACT | CAP_BITSTREAM_RLE | CAP_STREAMING,
        };
        let manifest = DebugManifest {
            schema_hash: 0x1234,
            board: "Alchitry Pt V2".to_owned(),
            profile: alchitry_project::ResolvedDebugProfile::Full,
            transport: alchitry_project::DebugTransportChoice::Jtag,
            probe_width: 32,
            capture_width: 16,
            ram_width: 36,
            ram_depth: 64,
            page_words: 16,
            jtag_chain: 4,
            clock_signal: "clk".to_owned(),
            clock_freq_hz: Some(12_000_000),
            signals: vec![
                ManifestSignal {
                    lucid_path: "delta".to_owned(),
                    lsb: 0,
                    width: 8,
                    radix: Some("signed".to_owned()),
                },
                ManifestSignal {
                    lucid_path: "fsm".to_owned(),
                    lsb: 8,
                    width: 8,
                    radix: Some("enum".to_owned()),
                },
                ManifestSignal {
                    lucid_path: "extra".to_owned(),
                    lsb: 16,
                    width: 16,
                    radix: None,
                },
            ],
        };
        st.attach(decoupled_info, Some(manifest));
        assert!(
            st.enabled_bit_count() <= 16,
            "attach enabled {} bits exceeding capture_width 16",
            st.enabled_bit_count()
        );
        compute_compactor_routing(&st.build_enable_mask(), 16)
            .expect("initial enable_mask must be routable into capture_width");

        // Trying to also enable `extra` (16b) when 16b are already enabled must be refused
        st.toggle_signal_enabled(2);
        assert!(st.enabled_bit_count() <= 16);

        // Trying to disable ALL rows down to 0 bits must keep at least one row enabled
        st.toggle_signal_enabled(0);
        st.toggle_signal_enabled(1);
        assert!(st.enabled_bit_count() > 0);

        // Re-enable both 8-bit rows (`delta` + `fsm` = 16b)
        if !st.rows[0].enabled {
            st.toggle_signal_enabled(0);
        }
        if !st.rows[1].enabled {
            st.toggle_signal_enabled(1);
        }

        // 2. Full paged mode (`rle_enabled = true`) depth must account for keyframe + 1-bit token prefix
        let paged_depth = st.effective_uncompressed_depth();
        st.rle_enabled = false;
        let raw_depth = st.effective_uncompressed_depth();
        assert!(
            paged_depth < raw_depth,
            "Full paged depth ({paged_depth}) must be less than raw bit-exact depth ({raw_depth})"
        );

        // 3. Per-bit triggers on an 8-bit signal map 1:1 to individual hardware trigger bits
        st.rows[0].bit_triggers[0] = TriggerRule::Rising;
        st.rows[0].bit_triggers[3] = TriggerRule::High;
        let rules = st.build_trigger_rules();
        assert_eq!(rules[0], TriggerRule::Rising);
        assert_eq!(rules[3], TriggerRule::High);
        assert!(
            [1, 2, 4, 5, 6, 7]
                .iter()
                .all(|&b| rules[b] == TriggerRule::DontCare),
            "unset bits on multi-bit signal must remain DontCare: {:?}",
            &rules[0..8]
        );
        // Independent analog & signed toggles combine orthogonally with base radix
        st.toggle_signal_analog(0);
        assert!(st.rows[0].analog);
        assert!(st.rows[0].signed);
        assert_eq!(st.rows[0].effective_value_radix(), ValueRadix::SignedDec);
        assert_eq!(st.rows[0].effective_canvas_radix(), ValueRadix::Analog);
        st.set_signal_radix(0, ValueRadix::Hex);
        assert_eq!(st.rows[0].effective_value_radix(), ValueRadix::Hex);
        assert_eq!(st.rows[0].effective_canvas_radix(), ValueRadix::Analog);
        st.toggle_signal_analog(0);
        assert_eq!(st.rows[0].effective_canvas_radix(), ValueRadix::Hex);

        // 4. Signed radix, enum radix, precise decimated period, and sparse-cycle OverflowGap timestamp
        st.decim_div = 999; // 12 MHz / 1000 = 12 kHz => exact 83_333_333 ps
        let cap = DecodedCapture {
            probe_width: 32,
            samples: vec![
                DecodedSample {
                    cycle: 0,
                    words: vec![0x0000_01FF], // delta = -1 (0xFF), fsm = 1
                },
                DecodedSample {
                    cycle: 10,
                    words: vec![0x0000_02FE], // delta = -2 (0xFE), fsm = 2
                },
            ],
            trigger_index: Some(0),
            total_samples: 11,
            wrapped: false,
            dropped_cycles: 5,
        };
        let wave = st.apply_decoded_capture(&cap);
        assert_eq!(wave.clock_period_ps, Some(83_333_333));
        let delta_sig = &wave.groups[0].signals[0];
        assert!(
            delta_sig.signed,
            "signed radix must set WaveSignal.signed = true"
        );
        assert_eq!(delta_sig.numeric_range(), Some((-2.0, -1.0)));
        assert_eq!(wave.groups[0].signals[1].default_radix, ValueRadix::Enum);
        assert_eq!(
            wave.overflow_gaps[0].end_time_ps, wave.duration_ps,
            "OverflowGap end_time_ps must match actual cycle-based duration_ps"
        );
    }
}
