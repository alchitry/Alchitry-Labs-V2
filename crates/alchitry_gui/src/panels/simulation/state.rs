use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

use alchitry_sim::{NameMap, Simulator, TestReport, TestStatus};
#[cfg(test)]
use alchitry_waveform::SignalValueKind;
use alchitry_waveform::{
    EnumStateTable, LoadedWaveform, ValueRadix, WaveGroup, WaveSignal, format_time_ps,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use crate::services::jobs::SimulationJobConfig;

use super::analysis::ProjectWaveformIndex;

pub(crate) const PINNED_GROUP_ID: &str = "pinned";
const LAYOUTS_FILE_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum SimulationRunState {
    #[default]
    Idle,
    Running {
        title: String,
    },
    Finished {
        summary: String,
        success: bool,
    },
    Failed(String),
    Cancelled,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum WaveformLoadState {
    #[default]
    Unavailable,
    Loading,
    Loaded(Arc<LoadedWaveform>),
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignalScopeFilter {
    #[default]
    Ports,
    WithInternal,
    All,
}

impl SignalScopeFilter {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Ports => "Ports",
            Self::WithInternal => "+Internal",
            Self::All => "All",
        }
    }
}

/// Per-testbench waveform layout preferences persisted in `.alchitry/waveform_layouts.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedWaveformLayout {
    #[serde(default)]
    pub(crate) pinned_signals: Vec<String>,
    #[serde(default)]
    pub(crate) radix_overrides: BTreeMap<String, ValueRadix>,
    #[serde(default)]
    pub(crate) global_radix: Option<ValueRadix>,
    #[serde(default)]
    pub(crate) expanded_groups: Vec<String>,
    #[serde(default)]
    pub(crate) expanded_signals: Vec<String>,
    #[serde(default)]
    pub(crate) scope_filter: SignalScopeFilter,
    #[serde(default)]
    pub(crate) hide_static: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SavedWaveformLayoutsFile {
    #[serde(default = "default_layouts_version")]
    pub(crate) version: u32,
    #[serde(default)]
    pub(crate) layouts: BTreeMap<String, SavedWaveformLayout>,
}

fn default_layouts_version() -> u32 {
    LAYOUTS_FILE_VERSION
}

impl Default for SavedWaveformLayoutsFile {
    fn default() -> Self {
        Self {
            version: LAYOUTS_FILE_VERSION,
            layouts: BTreeMap::new(),
        }
    }
}

pub(crate) fn waveform_layouts_path(project_root: &Path) -> PathBuf {
    project_root.join(".alchitry").join("waveform_layouts.json")
}

pub(crate) fn load_saved_layouts_file(project_root: &Path) -> HashMap<String, SavedWaveformLayout> {
    let path = waveform_layouts_path(project_root);
    let Ok(text) = fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str::<SavedWaveformLayoutsFile>(&text)
        .map(|file| file.layouts.into_iter().collect())
        .unwrap_or_default()
}

pub(crate) fn save_layouts_file(
    project_root: &Path,
    layouts: &HashMap<String, SavedWaveformLayout>,
) -> std::io::Result<()> {
    let path = waveform_layouts_path(project_root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = SavedWaveformLayoutsFile {
        version: LAYOUTS_FILE_VERSION,
        layouts: layouts
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    };
    let json = serde_json::to_string_pretty(&file)
        .map_err(|err| std::io::Error::other(format!("serialize waveform layouts: {err}")))?;
    fs::write(path, json)
}

pub(crate) fn layout_key_for_entry(entry: &TestEntry, project_root: Option<&Path>) -> String {
    if let Some(root) = project_root
        && let Ok(rel) = entry.report.file.strip_prefix(root)
    {
        return format!(
            "{}::{}",
            rel.to_string_lossy().replace('\\', "/"),
            entry.report.name
        );
    }
    entry.key.clone()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ConsoleFilter {
    #[default]
    All,
    Errors,
    Raw,
}

impl ConsoleFilter {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Errors => "Errors",
            Self::Raw => "Raw",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConsoleSeverity {
    Normal,
    Info,
    Warning,
    Error,
    Pass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleLine {
    pub(crate) text: String,
    pub(crate) timestamp_ps: Option<u64>,
    pub(crate) severity: ConsoleSeverity,
    pub(crate) location: Option<(PathBuf, u32)>,
}

#[derive(Clone, Debug)]
pub(crate) struct TestEntry {
    pub(crate) key: String,
    pub(crate) report: TestReport,
    pub(crate) waveform: WaveformLoadState,
    pub(crate) name_map: Option<Arc<NameMap>>,
    pub(crate) console_lines: Vec<ConsoleLine>,
}

impl TestEntry {
    pub(crate) fn from_report(report: TestReport) -> Self {
        let key = format!("{}::{}", report.file.display(), report.name);
        let waveform = if report.waveform.as_ref().is_some_and(|path| path.is_file()) {
            WaveformLoadState::Loading
        } else {
            WaveformLoadState::Unavailable
        };
        let console_lines = parse_console_lines(&report);
        Self {
            key,
            report,
            waveform,
            name_map: None,
            console_lines,
        }
    }

    pub(crate) fn file_name(&self) -> String {
        self.report
            .file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("testbench")
            .to_owned()
    }
}

/// Lightweight copyable snapshot of the waveform viewport's time axis and markers,
/// used by waveform canvases during `paint` to avoid deep-cloning `WaveformViewport`
/// on every frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WaveformTimeWindow {
    pub(crate) start_time_ps: u64,
    pub(crate) end_time_ps: u64,
    pub(crate) view_start_ps: f64,
    pub(crate) view_end_ps: f64,
    pub(crate) cursor_ps: Option<u64>,
    pub(crate) ref_cursor_ps: Option<u64>,
    pub(crate) hover_ps: Option<u64>,
}

impl WaveformTimeWindow {
    #[inline]
    pub(crate) fn visible_span_ps(&self) -> f64 {
        (self.view_end_ps - self.view_start_ps).max(1.0)
    }

    #[inline]
    pub(crate) fn time_to_x(&self, time_ps: f64, width_px: f32) -> f32 {
        if width_px <= 0.0 {
            return 0.0;
        }
        let frac = (time_ps - self.view_start_ps) / self.visible_span_ps();
        (frac * f64::from(width_px)) as f32
    }

    #[inline]
    pub(crate) fn x_to_time_ps(&self, x: f32, width_px: f32) -> u64 {
        if width_px <= 0.0 {
            return self.start_time_ps;
        }
        let frac = (f64::from(x) / f64::from(width_px)).clamp(0.0, 1.0);
        let t = self.view_start_ps + frac * self.visible_span_ps();
        let lo = self.start_time_ps as f64;
        let hi = self.end_time_ps.max(self.start_time_ps) as f64;
        t.round().clamp(lo, hi) as u64
    }
}

/// Interactive timeline and signal display state for the waveform canvas.
#[derive(Clone, Debug)]
pub(crate) struct WaveformViewport {
    pub(crate) start_time_ps: u64,
    pub(crate) end_time_ps: u64,
    pub(crate) view_start_ps: f64,
    pub(crate) view_end_ps: f64,
    pub(crate) cursor_ps: Option<u64>,
    pub(crate) ref_cursor_ps: Option<u64>,
    pub(crate) hover_ps: Option<u64>,
    pub(crate) selected_signal_id: Option<String>,
    pub(crate) pinned_signals: Vec<String>,
    pub(crate) expanded_groups: HashSet<String>,
    pub(crate) seeded_groups: HashSet<String>,
    pub(crate) expanded_signals: HashSet<String>,
    pub(crate) radix_overrides: HashMap<String, ValueRadix>,
    pub(crate) global_radix: Option<ValueRadix>,
    pub(crate) scope_filter: SignalScopeFilter,
    pub(crate) hide_static: bool,
    pub(crate) signal_filter: String,
    pub(crate) value_search_query: String,
    pub(crate) target_module: Option<String>,
    pub(crate) waveform_index: Arc<ProjectWaveformIndex>,
}

impl Default for WaveformViewport {
    fn default() -> Self {
        Self {
            start_time_ps: 0,
            end_time_ps: 100_000,
            view_start_ps: 0.0,
            view_end_ps: 100_000.0,
            cursor_ps: None,
            ref_cursor_ps: None,
            hover_ps: None,
            selected_signal_id: None,
            pinned_signals: Vec::new(),
            expanded_groups: HashSet::new(),
            seeded_groups: HashSet::new(),
            expanded_signals: HashSet::new(),
            radix_overrides: HashMap::new(),
            global_radix: None,
            scope_filter: SignalScopeFilter::Ports,
            hide_static: false,
            signal_filter: String::new(),
            value_search_query: String::new(),
            target_module: None,
            waveform_index: Arc::new(ProjectWaveformIndex::default()),
        }
    }
}

/// Right-side breathing room added by `fit_to_duration` and `roll_to_end` as a fraction of visible span.
pub(crate) const VIEWPORT_FIT_PAD_RATIO: f64 = 0.03;
/// Maximum zoom-out span as a fraction of the total waveform span.
pub(crate) const VIEWPORT_MAX_SPAN_RATIO: f64 = 1.15;
/// Extra over-pan margin allowed past the waveform end as a fraction of total span.
pub(crate) const VIEWPORT_RIGHT_OVERPAN_RATIO: f64 = 0.08;
/// Left-edge tolerance (fraction of total span) for considering the viewport to show the full timeline.
pub(crate) const VIEWPORT_FULL_SPAN_START_TOL: f64 = 0.02;
/// Right-edge / span tolerance (fraction of total span) for considering the viewport to show the full timeline.
pub(crate) const VIEWPORT_FULL_SPAN_END_TOL: f64 = 0.95;

impl WaveformViewport {
    #[inline]
    pub(crate) fn time_window(&self) -> WaveformTimeWindow {
        WaveformTimeWindow {
            start_time_ps: self.start_time_ps,
            end_time_ps: self.end_time_ps,
            view_start_ps: self.view_start_ps,
            view_end_ps: self.view_end_ps,
            cursor_ps: self.cursor_ps,
            ref_cursor_ps: self.ref_cursor_ps,
            hover_ps: self.hover_ps,
        }
    }

    /// Returns `(start_ps, end_ps, total_span_ps)` as `f64`, ensuring `end_ps >= start_ps + 1`
    /// and `total_span_ps >= 1.0`.
    #[inline]
    pub(crate) fn time_bounds(&self) -> (f64, f64, f64) {
        let start = self.start_time_ps as f64;
        let end = self.end_time_ps.max(self.start_time_ps.saturating_add(1)) as f64;
        let total = (end - start).max(1.0);
        (start, end, total)
    }

    /// Returns `true` when the current visible window spans virtually the entire waveform timeline.
    #[inline]
    pub(crate) fn is_showing_full_span(&self) -> bool {
        let (start, _, total) = self.time_bounds();
        self.view_start_ps <= start + total * VIEWPORT_FULL_SPAN_START_TOL
            && self.view_end_ps >= start + total * VIEWPORT_FULL_SPAN_END_TOL
    }

    #[cfg(test)]
    pub(crate) fn sync_for_waveform(
        &mut self,
        wave: &LoadedWaveform,
        failure_time_ps: Option<u64>,
    ) {
        self.start_time_ps = wave.start_time_ps;
        self.end_time_ps = wave.end_time_ps.max(wave.start_time_ps.saturating_add(1));
        self.seed_group_defaults(&wave.groups);
        self.fit_to_duration();
        self.ref_cursor_ps = None;
        self.hover_ps = None;
        self.cursor_ps = Some(
            failure_time_ps
                .filter(|&t| t > 0)
                .map_or(self.start_time_ps, |t| {
                    t.clamp(self.start_time_ps, self.end_time_ps)
                }),
        );
    }

    pub(crate) fn sync_for_waveform_with_layout(
        &mut self,
        wave: &LoadedWaveform,
        failure_time_ps: Option<u64>,
        target_module: Option<String>,
        saved_layout: Option<&SavedWaveformLayout>,
    ) {
        self.target_module = target_module;
        if let Some(layout) = saved_layout {
            self.apply_saved_layout(layout, wave);
        } else {
            self.pinned_signals.clear();
            self.radix_overrides.clear();
            self.global_radix = None;
            self.expanded_groups.clear();
            self.seeded_groups.clear();
            self.expanded_signals.clear();
            self.scope_filter = SignalScopeFilter::Ports;
            self.hide_static = false;
            self.seed_group_defaults(&wave.groups);
        }
        self.start_time_ps = wave.start_time_ps;
        self.end_time_ps = wave.end_time_ps.max(wave.start_time_ps.saturating_add(1));
        self.fit_to_duration();
        self.ref_cursor_ps = None;
        self.hover_ps = None;
        self.cursor_ps = Some(
            failure_time_ps
                .filter(|&t| t > 0)
                .map_or(self.start_time_ps, |t| {
                    t.clamp(self.start_time_ps, self.end_time_ps)
                }),
        );
    }

    pub(crate) fn to_saved_layout(&self) -> SavedWaveformLayout {
        let mut expanded_groups: Vec<String> = self.expanded_groups.iter().cloned().collect();
        expanded_groups.sort();
        let mut expanded_signals: Vec<String> = self.expanded_signals.iter().cloned().collect();
        expanded_signals.sort();
        SavedWaveformLayout {
            pinned_signals: self.pinned_signals.clone(),
            radix_overrides: self
                .radix_overrides
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
            global_radix: self.global_radix,
            expanded_groups,
            expanded_signals,
            scope_filter: self.scope_filter,
            hide_static: self.hide_static,
        }
    }

    pub(crate) fn apply_saved_layout(
        &mut self,
        layout: &SavedWaveformLayout,
        wave: &LoadedWaveform,
    ) {
        self.pinned_signals = layout.pinned_signals.clone();
        self.radix_overrides = layout
            .radix_overrides
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        self.global_radix = layout.global_radix;
        self.expanded_groups = layout.expanded_groups.iter().cloned().collect();
        self.expanded_signals = layout.expanded_signals.iter().cloned().collect();
        self.scope_filter = layout.scope_filter;
        self.hide_static = layout.hide_static;
        // Mark all existing groups as seeded so saved collapse states are respected.
        self.seeded_groups.clear();
        mark_groups_seeded(&wave.groups, &mut self.seeded_groups);
        if !self.pinned_signals.is_empty() && !self.seeded_groups.contains(PINNED_GROUP_ID) {
            self.seeded_groups.insert(PINNED_GROUP_ID.to_owned());
        }
    }

    fn seed_group_defaults(&mut self, groups: &[WaveGroup]) {
        for group in groups {
            if self.seeded_groups.insert(group.id.clone()) && group.default_expanded {
                self.expanded_groups.insert(group.id.clone());
            }
            self.seed_group_defaults(&group.subgroups);
        }
    }

    pub(crate) fn is_pinned(&self, signal_id: &str) -> bool {
        self.pinned_signals.iter().any(|id| id == signal_id)
    }

    pub(crate) fn pin_signal(&mut self, signal_id: &str) -> bool {
        if self.is_pinned(signal_id) {
            return false;
        }
        self.pinned_signals.push(signal_id.to_owned());
        self.expanded_groups.insert(PINNED_GROUP_ID.to_owned());
        self.seeded_groups.insert(PINNED_GROUP_ID.to_owned());
        true
    }

    pub(crate) fn unpin_signal(&mut self, signal_id: &str) -> bool {
        let before = self.pinned_signals.len();
        self.pinned_signals.retain(|id| id != signal_id);
        self.pinned_signals.len() != before
    }

    pub(crate) fn toggle_pin(&mut self, signal_id: &str) -> bool {
        if self.is_pinned(signal_id) {
            self.unpin_signal(signal_id);
            false
        } else {
            self.pin_signal(signal_id);
            true
        }
    }

    pub(crate) fn move_pinned_up(&mut self, idx: usize) -> bool {
        if idx == 0 || idx >= self.pinned_signals.len() {
            return false;
        }
        self.pinned_signals.swap(idx - 1, idx);
        true
    }

    pub(crate) fn move_pinned_down(&mut self, idx: usize) -> bool {
        if idx + 1 >= self.pinned_signals.len() {
            return false;
        }
        self.pinned_signals.swap(idx, idx + 1);
        true
    }

    /// Reorders pinned signal at `from_idx` into drop slot `slot` (`0..=pinned_signals.len()`).
    pub(crate) fn reorder_pinned_to_slot(&mut self, from_idx: usize, slot: usize) -> bool {
        let len = self.pinned_signals.len();
        if from_idx >= len {
            return false;
        }
        let target = slot.min(len);
        let dest = if target > from_idx {
            target - 1
        } else {
            target
        };
        if dest == from_idx {
            return false;
        }
        let item = self.pinned_signals.remove(from_idx);
        self.pinned_signals.insert(dest, item);
        true
    }

    pub(crate) fn fit_to_duration(&mut self) {
        let (start, end, total) = self.time_bounds();
        let pad = (total * VIEWPORT_FIT_PAD_RATIO).max(1.0);
        self.view_start_ps = start;
        self.view_end_ps = end + pad;
    }

    /// Pins a window of `desired_span` picoseconds to the live leading edge with standard right pad.
    pub(crate) fn roll_to_end(&mut self, desired_span: f64) {
        let (start_f, end_f, total) = self.time_bounds();
        let span = desired_span.max(1.0).min(total * VIEWPORT_MAX_SPAN_RATIO);
        let pad = (span * VIEWPORT_FIT_PAD_RATIO).max(1.0);
        let end = end_f + pad;
        let start = (end - span).max(start_f);
        self.view_start_ps = start;
        self.view_end_ps = (start + span).max(end);
    }

    /// Clamps the current visible window into `[start_time_ps, end_ps + overpan]`.
    pub(crate) fn clamp_to_bounds(&mut self) {
        let (start_f, end_f, total) = self.time_bounds();
        let max_end = end_f + total * VIEWPORT_RIGHT_OVERPAN_RATIO;
        if self.view_end_ps > max_end {
            let span = (self.view_end_ps - self.view_start_ps).min(max_end - start_f);
            self.view_end_ps = max_end;
            self.view_start_ps = (max_end - span).max(start_f);
        }
        if self.view_start_ps < start_f {
            let span = (self.view_end_ps - self.view_start_ps).max(1.0);
            self.view_start_ps = start_f;
            self.view_end_ps = (start_f + span).min(max_end).max(start_f + 1.0);
        }
    }

    #[inline]
    pub(crate) fn visible_span_ps(&self) -> f64 {
        self.time_window().visible_span_ps()
    }

    #[cfg(test)]
    pub(crate) fn time_to_x(&self, time_ps: f64, width_px: f32) -> f32 {
        self.time_window().time_to_x(time_ps, width_px)
    }

    #[inline]
    pub(crate) fn x_to_time_ps(&self, x: f32, width_px: f32) -> u64 {
        self.time_window().x_to_time_ps(x, width_px)
    }

    /// Zooms by `factor` (< 1.0 zooms in, > 1.0 zooms out) keeping `anchor_fraction` (0..=1) fixed.
    pub(crate) fn zoom_around(&mut self, anchor_fraction: f64, factor: f64) {
        let anchor_fraction = anchor_fraction.clamp(0.0, 1.0);
        let old_span = self.visible_span_ps();
        let (min_start, end_ps, total_span) = self.time_bounds();
        let max_span = total_span * VIEWPORT_MAX_SPAN_RATIO;
        let min_span = 10.0_f64.min(max_span);
        let new_span = (old_span * factor).clamp(min_span, max_span);
        let anchor_time = self.view_start_ps + anchor_fraction * old_span;
        let mut start = anchor_time - anchor_fraction * new_span;
        let mut end = start + new_span;
        let max_end = end_ps + total_span * VIEWPORT_RIGHT_OVERPAN_RATIO;
        if start < min_start {
            end += min_start - start;
            start = min_start;
        }
        if end > max_end {
            let overflow = end - max_end;
            start = (start - overflow).max(min_start);
            end = max_end;
        }
        self.view_start_ps = start;
        self.view_end_ps = end.max(start + min_span);
    }

    pub(crate) fn pan_by_pixels(&mut self, dx_px: f32, width_px: f32) -> bool {
        if width_px <= 0.0 {
            return false;
        }
        let before_start = self.view_start_ps;
        let before_end = self.view_end_ps;
        let span = self.visible_span_ps();
        let delta_ps = -(f64::from(dx_px) / f64::from(width_px)) * span;
        let (min_start, end_ps, total_span) = self.time_bounds();
        let max_end = end_ps + total_span * VIEWPORT_RIGHT_OVERPAN_RATIO;
        let mut start = self.view_start_ps + delta_ps;
        let mut end = self.view_end_ps + delta_ps;
        if start < min_start {
            end += min_start - start;
            start = min_start;
        }
        if end > max_end {
            let overflow = end - max_end;
            start = (start - overflow).max(min_start);
            end = max_end;
        }
        self.view_start_ps = start;
        self.view_end_ps = end.max(start + 1.0);
        (self.view_start_ps - before_start).abs() > 1e-9
            || (self.view_end_ps - before_end).abs() > 1e-9
    }

    /// Moves cursor to `time_ps` and recenters the viewport if `time_ps` is outside the visible span.
    pub(crate) fn jump_to_time(&mut self, time_ps: u64) {
        let clamped = time_ps.clamp(self.start_time_ps, self.end_time_ps.max(self.start_time_ps));
        self.cursor_ps = Some(clamped);
        let t = clamped as f64;
        if t < self.view_start_ps || t > self.view_end_ps {
            let span = self.visible_span_ps();
            let (min_start, end_ps, total_span) = self.time_bounds();
            let max_end = end_ps + total_span * VIEWPORT_RIGHT_OVERPAN_RATIO;
            let mut start = (t - span * 0.5).max(min_start);
            let mut end = start + span;
            if end > max_end {
                end = max_end;
                start = (end - span).max(min_start);
            }
            self.view_start_ps = start;
            self.view_end_ps = end.max(start + 1.0);
        }
    }

    pub(crate) fn is_signal_signed(&self, signal: &WaveSignal) -> bool {
        signal.signed
            || self
                .waveform_index
                .is_signal_signed(signal, self.target_module.as_deref())
    }

    pub(crate) fn enum_table_for(&self, signal: &WaveSignal) -> Option<Arc<EnumStateTable>> {
        self.waveform_index
            .resolve_fsm_table(signal, self.target_module.as_deref())
    }

    pub(crate) fn effective_radix(&self, signal: &WaveSignal) -> ValueRadix {
        if let Some(&override_radix) = self.radix_overrides.get(&signal.id) {
            return override_radix;
        }
        if let Some(global) = self.global_radix {
            return global;
        }
        if self.enum_table_for(signal).is_some() {
            return ValueRadix::Enum;
        }
        if signal.bits > 1 && self.is_signal_signed(signal) {
            return ValueRadix::SignedDec;
        }
        signal.default_radix
    }

    #[cfg(test)]
    pub(crate) fn format_signal_value(
        &self,
        signal: &WaveSignal,
        value: &SignalValueKind,
        radix: ValueRadix,
    ) -> String {
        let table = self.enum_table_for(signal);
        let signed = self.is_signal_signed(signal);
        value.format_with_enum(radix, signed, table.as_deref())
    }

    pub(crate) fn inspect_time_ps(&self) -> u64 {
        self.hover_ps
            .or(self.cursor_ps)
            .unwrap_or(self.start_time_ps)
    }

    pub(crate) fn delta_label(&self, clock_period_ps: Option<u64>) -> Option<String> {
        let a = self.cursor_ps?;
        let b = self.ref_cursor_ps?;
        let delta = a.abs_diff(b);
        let mut label = format!("Δt {}", format_time_ps(delta));
        if let Some(period) = clock_period_ps
            && period > 0
        {
            let cycles = delta as f64 / period as f64;
            if (cycles - cycles.round()).abs() < 0.02 {
                let n = cycles.round() as u64;
                label.push_str(&format!(" ({n} cyc)"));
            } else {
                label.push_str(&format!(" ({cycles:.1} cyc)"));
            }
        }
        Some(label)
    }

    pub(crate) fn set_scope_filter(
        &mut self,
        scope: SignalScopeFilter,
        wave: Option<&LoadedWaveform>,
    ) {
        self.scope_filter = scope;
        if let Some(wave) = wave {
            match scope {
                SignalScopeFilter::Ports => {
                    for group in &wave.groups {
                        if group.id == "ports"
                            || group.id == "top"
                            || (group.id.starts_with("sub/") && group.default_expanded)
                        {
                            self.expanded_groups.insert(group.id.clone());
                        } else {
                            self.expanded_groups.remove(&group.id);
                        }
                    }
                }
                SignalScopeFilter::WithInternal => {
                    for group in &wave.groups {
                        if group.id == "ports"
                            || group.id == "top"
                            || group.id == "internal"
                            || group.id.starts_with("sub/")
                        {
                            self.expanded_groups.insert(group.id.clone());
                        } else {
                            self.expanded_groups.remove(&group.id);
                        }
                    }
                }
                SignalScopeFilter::All => {
                    expand_all_groups(&wave.groups, &mut self.expanded_groups);
                }
            }
        }
    }
}

fn mark_groups_seeded(groups: &[WaveGroup], seeded: &mut HashSet<String>) {
    for group in groups {
        seeded.insert(group.id.clone());
        mark_groups_seeded(&group.subgroups, seeded);
    }
}

fn expand_all_groups(groups: &[WaveGroup], expanded: &mut HashSet<String>) {
    for group in groups {
        expanded.insert(group.id.clone());
        expand_all_groups(&group.subgroups, expanded);
    }
}

/// One flattened row rendered synchronously in both the Signal list and the Waveform canvas.
#[derive(Clone, Debug)]
pub(crate) enum VisibleRow {
    GroupHeader {
        id: String,
        label: String,
        depth: usize,
        expanded: bool,
        signal_count: usize,
    },
    Signal {
        signal: Arc<WaveSignal>,
        depth: usize,
        has_children: bool,
        expanded: bool,
        radix: ValueRadix,
        signed: bool,
        pinned_index: Option<usize>,
        is_pinned: bool,
        is_bit_slice: bool,
        enum_table: Option<Arc<EnumStateTable>>,
        numeric_range: Option<(f64, f64)>,
    },
}

/// Caches `Arc<WaveSignal>` handles and lazily-expanded 1-bit children for a
/// `LoadedWaveform` so interactive hover/pan/zoom repaints never deep-clone
/// `WaveSignal::transitions` vectors or re-slice bit transitions on every frame.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExpandedBitsCache {
    wave: Option<Weak<LoadedWaveform>>,
    signal_arcs: HashMap<usize, Arc<WaveSignal>>,
    entries: HashMap<String, Vec<Arc<WaveSignal>>>,
}

impl ExpandedBitsCache {
    fn sync_wave(&mut self, wave: &Arc<LoadedWaveform>) {
        let same_wave = self
            .wave
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|prev| Arc::ptr_eq(&prev, wave));
        if !same_wave {
            self.signal_arcs.clear();
            self.entries.clear();
            self.wave = Some(Arc::downgrade(wave));
        }
    }

    /// Returns a cached `Arc<WaveSignal>` for `signal`.
    ///
    /// Precondition: `signal` must be borrowed directly from `wave` (not a
    /// stack temporary) so its address uniquely identifies the signal for the
    /// lifetime of `wave`.
    pub(crate) fn arc_for(
        &mut self,
        wave: &Arc<LoadedWaveform>,
        signal: &WaveSignal,
    ) -> Arc<WaveSignal> {
        self.sync_wave(wave);
        let key = std::ptr::from_ref(signal) as usize;
        self.signal_arcs
            .entry(key)
            .or_insert_with(|| Arc::new(signal.clone()))
            .clone()
    }

    pub(crate) fn bits_for(
        &mut self,
        wave: &Arc<LoadedWaveform>,
        signal: &WaveSignal,
    ) -> &[Arc<WaveSignal>] {
        self.sync_wave(wave);
        self.entries
            .entry(signal.id.clone())
            .or_insert_with(|| signal.expand_bits().into_iter().map(Arc::new).collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VisibleRowsCacheKey {
    wave_ptr: usize,
    scope_filter: SignalScopeFilter,
    hide_static: bool,
    signal_filter: String,
    expanded_groups: HashSet<String>,
    expanded_signals: HashSet<String>,
    pinned_signals: Vec<String>,
    global_radix: Option<ValueRadix>,
    radix_overrides: HashMap<String, ValueRadix>,
    target_module: Option<String>,
}

impl VisibleRowsCacheKey {
    fn from_state(wave: &Arc<LoadedWaveform>, viewport: &WaveformViewport) -> Self {
        Self {
            wave_ptr: Arc::as_ptr(wave) as usize,
            scope_filter: viewport.scope_filter,
            hide_static: viewport.hide_static,
            signal_filter: viewport.signal_filter.clone(),
            expanded_groups: viewport.expanded_groups.clone(),
            expanded_signals: viewport.expanded_signals.clone(),
            pinned_signals: viewport.pinned_signals.clone(),
            global_radix: viewport.global_radix,
            radix_overrides: viewport.radix_overrides.clone(),
            target_module: viewport.target_module.clone(),
        }
    }
}

/// Caches the flattened `Arc<Vec<VisibleRow>>` across hover, pan, zoom, scroll,
/// and cursor-selection frames where only viewport timing/selection changes.
#[derive(Default)]
pub(crate) struct VisibleRowsCache {
    wave: Option<Weak<LoadedWaveform>>,
    waveform_index: Option<Weak<ProjectWaveformIndex>>,
    key: Option<VisibleRowsCacheKey>,
    rows: Option<Arc<Vec<VisibleRow>>>,
}

impl VisibleRowsCache {
    pub(crate) fn get_or_build(
        &mut self,
        wave: &Arc<LoadedWaveform>,
        viewport: &WaveformViewport,
        bit_cache: &mut ExpandedBitsCache,
    ) -> Arc<Vec<VisibleRow>> {
        let same_wave = self
            .wave
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|prev| Arc::ptr_eq(&prev, wave));
        let same_index = self
            .waveform_index
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|prev| Arc::ptr_eq(&prev, &viewport.waveform_index));
        if same_wave
            && same_index
            && let (Some(cached_key), Some(rows)) = (&self.key, &self.rows)
            && cached_key.scope_filter == viewport.scope_filter
            && cached_key.hide_static == viewport.hide_static
            && cached_key.signal_filter == viewport.signal_filter
            && cached_key.global_radix == viewport.global_radix
            && cached_key.target_module == viewport.target_module
            && cached_key.pinned_signals == viewport.pinned_signals
            && cached_key.expanded_groups == viewport.expanded_groups
            && cached_key.expanded_signals == viewport.expanded_signals
            && cached_key.radix_overrides == viewport.radix_overrides
        {
            return Arc::clone(rows);
        }
        let rows = Arc::new(flatten_visible_rows_cached(wave, viewport, bit_cache));
        self.wave = Some(Arc::downgrade(wave));
        self.waveform_index = Some(Arc::downgrade(&viewport.waveform_index));
        self.key = Some(VisibleRowsCacheKey::from_state(wave, viewport));
        self.rows = Some(Arc::clone(&rows));
        rows
    }

    pub(crate) fn invalidate(&mut self) {
        self.key = None;
        self.rows = None;
    }
}

fn parse_bit_child_id(signal_id: &str) -> Option<(&str, u32)> {
    let (parent, tail) = signal_id.rsplit_once("/[")?;
    let idx_str = tail.strip_suffix(']')?;
    if idx_str.is_empty() || !idx_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((parent, idx_str.parse::<u32>().ok()?))
}

fn bit_is_static(parent: &WaveSignal, bit_index: u32) -> bool {
    if !parent.is_loaded() {
        return false;
    }
    if let Some(summary) = parent.transitions.global_summary()
        && let Some(bit_summary) = summary.summarize_bit(bit_index)
    {
        return bit_summary.is_some();
    }
    let bit_pos = bit_index as usize;
    let raw = parent.transitions.raw_view();
    let mut first_val: Option<alchitry_waveform::BitState> = None;
    for i in 0..raw.len() {
        let Some(val) = raw.bit_at(i, bit_pos) else {
            continue;
        };
        if let Some(prev) = first_val {
            if prev != val {
                return false;
            }
        } else {
            first_val = Some(val);
        }
    }
    true
}

fn bit_child_matches_filter(signal: &WaveSignal, filter: &str, hide_static: bool) -> bool {
    // Only match individual bit indices when the query explicitly contains a bracket
    // (e.g. `led[3]` or `[0]`), so digit-only searches like `"0"` or `"1"` do not
    // match and auto-expand unrelated multi-bit buses.
    if (!filter.contains('[') && !filter.contains(']')) || !signal.can_expand_bits() {
        return false;
    }
    if hide_static
        && !signal.is_clock_without_loading()
        && signal.is_static_if_loaded().unwrap_or(false)
    {
        return false;
    }
    let name_lower = signal.name.to_ascii_lowercase();
    let path_lower = signal.full_path.to_ascii_lowercase();
    (0..signal.bits).any(|bit| {
        (format!("{name_lower}[{bit}]").contains(filter)
            || format!("{path_lower}[{bit}]").contains(filter))
            && (!hide_static || !bit_is_static(signal, bit))
    })
}

fn search_structural_signal<'a>(
    wave: &'a LoadedWaveform,
    signal_id: &str,
) -> Option<&'a WaveSignal> {
    fn search_signals<'a>(signals: &'a [WaveSignal], target: &str) -> Option<&'a WaveSignal> {
        for sig in signals {
            if sig.id == target {
                return Some(sig);
            }
            if let Some(found) = search_signals(&sig.children, target) {
                return Some(found);
            }
        }
        None
    }

    fn search_groups<'a>(groups: &'a [WaveGroup], target: &str) -> Option<&'a WaveSignal> {
        for group in groups {
            if let Some(found) = search_signals(&group.signals, target) {
                return Some(found);
            }
            if let Some(found) = search_groups(&group.subgroups, target) {
                return Some(found);
            }
        }
        None
    }

    search_groups(&wave.groups, signal_id)
}

/// Finds a signal by ID anywhere in the waveform tree, returning `(signal, is_bit_slice)`
/// where `is_bit_slice` is `true` for lazily-expanded 1-bit slices such as `ports/led/[3]`.
pub(crate) fn find_signal_with_kind(
    wave: &LoadedWaveform,
    signal_id: &str,
) -> Option<(Arc<WaveSignal>, bool)> {
    find_signal_with_kind_cached(wave, signal_id, None)
}

fn find_signal_with_kind_cached(
    wave: &LoadedWaveform,
    signal_id: &str,
    bit_cache: Option<&mut (&Arc<LoadedWaveform>, &mut ExpandedBitsCache)>,
) -> Option<(Arc<WaveSignal>, bool)> {
    if let Some(found) = search_structural_signal(wave, signal_id) {
        let arc = if let Some((wave_arc, cache)) = bit_cache {
            cache.arc_for(wave_arc, found)
        } else {
            Arc::new(found.clone())
        };
        return Some((arc, false));
    }
    if let Some((parent_id, bit_idx)) = parse_bit_child_id(signal_id)
        && let Some(parent) = search_structural_signal(wave, parent_id)
        && parent.can_expand_bits()
        && bit_idx < parent.bits
    {
        if !parent.is_loaded() {
            // Keep bit slices of unloaded lazy signals non-blocking via a zero-copy
            // lazy BitSlice so callers (value search, pinned rows, etc.) never
            // synchronously decode `wellen` on the UI paint thread.
            let slice_sig = WaveSignal {
                id: format!("{}/[{bit_idx}]", parent.id),
                name: format!("{}[{bit_idx}]", parent.name),
                full_path: format!("{}[{bit_idx}]", parent.full_path),
                bits: 1,
                signed: false,
                role: parent.role,
                is_clock: false,
                default_radix: ValueRadix::Binary,
                transitions: parent.transitions.slice_bits(parent.bits, bit_idx, 1),
                children: Vec::new(),
            };
            return Some((Arc::new(slice_sig), true));
        }
        if let Some((wave_arc, cache)) = bit_cache {
            return cache
                .bits_for(wave_arc, parent)
                .get(bit_idx as usize)
                .cloned()
                .map(|sig| (sig, true));
        }
        return parent.slice_bit(bit_idx).map(|sig| (Arc::new(sig), true));
    }
    None
}

/// Finds a signal by ID anywhere in the waveform tree (including expanded array/struct/DFF
/// children and lazily-expanded individual bit slices such as `ports/led/[3]`).
#[cfg(test)]
pub(crate) fn find_signal_by_id(wave: &LoadedWaveform, signal_id: &str) -> Option<WaveSignal> {
    find_signal_with_kind(wave, signal_id).map(|(sig, _)| (*sig).clone())
}

/// Flattens a `LoadedWaveform` into visible rows according to pinning, expansion, scope, static toggle, and filter text.
#[cfg(test)]
pub(crate) fn flatten_visible_rows(
    wave: &LoadedWaveform,
    viewport: &WaveformViewport,
) -> Vec<VisibleRow> {
    flatten_visible_rows_inner(wave, None, viewport)
}

/// Same as [`flatten_visible_rows`], reusing `bit_cache` across frames for expanded multi-bit signals.
pub(crate) fn flatten_visible_rows_cached(
    wave: &Arc<LoadedWaveform>,
    viewport: &WaveformViewport,
    bit_cache: &mut ExpandedBitsCache,
) -> Vec<VisibleRow> {
    flatten_visible_rows_inner(wave, Some((wave, bit_cache)), viewport)
}

fn flatten_visible_rows_inner(
    wave: &LoadedWaveform,
    mut bit_cache: Option<(&Arc<LoadedWaveform>, &mut ExpandedBitsCache)>,
    viewport: &WaveformViewport,
) -> Vec<VisibleRow> {
    let filter = viewport.signal_filter.trim().to_ascii_lowercase();
    let filtering = !filter.is_empty();
    let mut rows = Vec::new();

    // Top "Pinned" section (ignores scope_filter and hide_static so curated debug signals stay visible).
    if !viewport.pinned_signals.is_empty() {
        let mut resolved_pinned: Vec<(usize, Arc<WaveSignal>, bool)> = Vec::new();
        for (pin_idx, sig_id) in viewport.pinned_signals.iter().enumerate() {
            let Some((sig, is_bit_slice)) =
                find_signal_with_kind_cached(wave, sig_id, bit_cache.as_mut())
            else {
                continue;
            };
            if filtering && !subtree_signal_matches(&sig, &filter, false) {
                continue;
            }
            resolved_pinned.push((pin_idx, sig, is_bit_slice));
        }

        if !resolved_pinned.is_empty() {
            let expanded = filtering || viewport.expanded_groups.contains(PINNED_GROUP_ID);
            rows.push(VisibleRow::GroupHeader {
                id: PINNED_GROUP_ID.to_owned(),
                label: "Pinned".to_owned(),
                depth: 0,
                expanded,
                signal_count: resolved_pinned.len(),
            });
            if expanded {
                for (pin_idx, signal, is_bit_slice) in &resolved_pinned {
                    collect_pinned_signal_rows(
                        signal,
                        *pin_idx,
                        *is_bit_slice,
                        &filter,
                        filtering,
                        viewport,
                        bit_cache.as_mut(),
                        &mut rows,
                    );
                }
            }
        }
    }

    for group in &wave.groups {
        if !filtering && !group_visible_for_scope(group, viewport.scope_filter) {
            continue;
        }
        collect_group_rows(
            group,
            0,
            &filter,
            filtering,
            viewport,
            bit_cache.as_mut(),
            &mut rows,
        );
    }
    rows
}

fn collect_bit_child_rows(
    parent: &WaveSignal,
    child_depth: usize,
    filter: &str,
    hide_static: bool,
    viewport: &WaveformViewport,
    bit_cache: Option<&mut (&Arc<LoadedWaveform>, &mut ExpandedBitsCache)>,
    out: &mut Vec<VisibleRow>,
) {
    if !parent.is_loaded() {
        // Wait for background preload of `parent` before expanding its bit rows.
        return;
    }
    let owned_bits: Vec<Arc<WaveSignal>>;
    let bit_signals: &[Arc<WaveSignal>] = if let Some((wave_arc, cache)) = bit_cache {
        cache.bits_for(wave_arc, parent)
    } else {
        owned_bits = parent.expand_bits().into_iter().map(Arc::new).collect();
        &owned_bits
    };
    for bit_sig in bit_signals {
        if !signal_matches(bit_sig, filter, hide_static) {
            continue;
        }
        out.push(VisibleRow::Signal {
            signal: Arc::clone(bit_sig),
            depth: child_depth,
            has_children: false,
            expanded: false,
            radix: ValueRadix::Binary,
            signed: false,
            pinned_index: None,
            is_pinned: viewport.is_pinned(&bit_sig.id),
            is_bit_slice: true,
            enum_table: None,
            numeric_range: None,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_pinned_signal_rows(
    signal: &Arc<WaveSignal>,
    pin_idx: usize,
    is_bit_slice: bool,
    filter: &str,
    filtering: bool,
    viewport: &WaveformViewport,
    mut bit_cache: Option<&mut (&Arc<LoadedWaveform>, &mut ExpandedBitsCache)>,
    out: &mut Vec<VisibleRow>,
) {
    let self_matches = signal_matches(signal, filter, false);
    let has_structural_children = !signal.children.is_empty();
    let can_expand_bits = !is_bit_slice && signal.can_expand_bits();
    let has_children = has_structural_children || can_expand_bits;
    let structural_child_matches = signal
        .children
        .iter()
        .any(|child| subtree_signal_matches(child, filter, false));
    let bit_filter_matches = filtering
        && !self_matches
        && can_expand_bits
        && bit_child_matches_filter(signal, filter, false);
    let expanded = has_children
        && ((filtering && (structural_child_matches || bit_filter_matches))
            || viewport.expanded_signals.contains(&signal.id));
    let enum_table = if is_bit_slice {
        None
    } else {
        viewport.enum_table_for(signal)
    };
    let signed = !is_bit_slice && viewport.is_signal_signed(signal);
    let radix = if is_bit_slice {
        ValueRadix::Binary
    } else {
        viewport.effective_radix(signal)
    };
    let numeric_range = (radix == ValueRadix::Analog)
        .then(|| signal.numeric_range_signed_if_loaded(signed).flatten())
        .flatten();
    out.push(VisibleRow::Signal {
        signal: Arc::clone(signal),
        depth: 1,
        has_children,
        expanded,
        radix,
        signed,
        pinned_index: Some(pin_idx),
        is_pinned: true,
        is_bit_slice,
        enum_table,
        numeric_range,
    });
    if expanded {
        if has_structural_children {
            for child in &signal.children {
                collect_signal_rows(
                    child,
                    2,
                    filter,
                    filtering,
                    viewport,
                    bit_cache.as_deref_mut(),
                    out,
                );
            }
        } else if can_expand_bits {
            collect_bit_child_rows(signal, 2, filter, false, viewport, bit_cache, out);
        }
    }
}

fn group_visible_for_scope(group: &WaveGroup, scope: SignalScopeFilter) -> bool {
    match scope {
        SignalScopeFilter::Ports => {
            group.id == "ports"
                || group.id == "top"
                || group.id == "hw_debugger"
                || group.id.starts_with("sub/")
        }
        SignalScopeFilter::WithInternal => {
            group.id == "ports"
                || group.id == "top"
                || group.id == "internal"
                || group.id == "hw_debugger"
                || group.id.starts_with("sub/")
        }
        SignalScopeFilter::All => true,
    }
}

fn collect_group_rows(
    group: &WaveGroup,
    depth: usize,
    filter: &str,
    filtering: bool,
    viewport: &WaveformViewport,
    mut bit_cache: Option<&mut (&Arc<LoadedWaveform>, &mut ExpandedBitsCache)>,
    out: &mut Vec<VisibleRow>,
) {
    let expanded = filtering || viewport.expanded_groups.contains(&group.id);
    let expanded_groups = (!filtering).then_some(&viewport.expanded_groups);
    let matching_count =
        count_matching_signals(group, filter, viewport.hide_static, expanded_groups, true);
    if filtering && matching_count == 0 {
        return;
    }
    out.push(VisibleRow::GroupHeader {
        id: group.id.clone(),
        label: group.label.clone(),
        depth,
        expanded,
        signal_count: matching_count,
    });
    if !expanded {
        return;
    }
    for signal in &group.signals {
        collect_signal_rows(
            signal,
            depth + 1,
            filter,
            filtering,
            viewport,
            bit_cache.as_deref_mut(),
            out,
        );
    }
    for subgroup in &group.subgroups {
        collect_group_rows(
            subgroup,
            depth + 1,
            filter,
            filtering,
            viewport,
            bit_cache.as_deref_mut(),
            out,
        );
    }
}

fn collect_signal_rows(
    signal: &WaveSignal,
    depth: usize,
    filter: &str,
    filtering: bool,
    viewport: &WaveformViewport,
    mut bit_cache: Option<&mut (&Arc<LoadedWaveform>, &mut ExpandedBitsCache)>,
    out: &mut Vec<VisibleRow>,
) {
    let self_matches = signal_matches(signal, filter, viewport.hide_static);
    let has_structural_children = !signal.children.is_empty();
    let can_expand_bits = signal.can_expand_bits();
    let structural_child_matches = signal
        .children
        .iter()
        .any(|child| subtree_signal_matches(child, filter, viewport.hide_static));
    let bit_filter_matches = filtering
        && !self_matches
        && can_expand_bits
        && bit_child_matches_filter(signal, filter, viewport.hide_static);
    if !self_matches && !structural_child_matches && !bit_filter_matches {
        return;
    }
    let has_children = has_structural_children || can_expand_bits;
    let expanded = has_children
        && ((filtering && (structural_child_matches || bit_filter_matches))
            || viewport.expanded_signals.contains(&signal.id));
    let enum_table = viewport.enum_table_for(signal);
    let signed = viewport.is_signal_signed(signal);
    let radix = viewport.effective_radix(signal);
    let signal_arc = if let Some((wave_arc, cache)) = bit_cache.as_deref_mut() {
        cache.arc_for(wave_arc, signal)
    } else {
        Arc::new(signal.clone())
    };
    let numeric_range = (radix == ValueRadix::Analog)
        .then(|| signal_arc.numeric_range_signed_if_loaded(signed).flatten())
        .flatten();
    out.push(VisibleRow::Signal {
        signal: signal_arc,
        depth,
        has_children,
        expanded,
        radix,
        signed,
        pinned_index: None,
        is_pinned: viewport.is_pinned(&signal.id),
        is_bit_slice: false,
        enum_table,
        numeric_range,
    });
    if expanded {
        if has_structural_children {
            for child in &signal.children {
                collect_signal_rows(
                    child,
                    depth + 1,
                    filter,
                    filtering,
                    viewport,
                    bit_cache.as_deref_mut(),
                    out,
                );
            }
        } else if can_expand_bits {
            collect_bit_child_rows(
                signal,
                depth + 1,
                filter,
                viewport.hide_static,
                viewport,
                bit_cache,
                out,
            );
        }
    }
}

fn signal_matches(signal: &WaveSignal, filter: &str, hide_static: bool) -> bool {
    if !filter.is_empty()
        && !signal.name.to_ascii_lowercase().contains(filter)
        && !signal.full_path.to_ascii_lowercase().contains(filter)
    {
        return false;
    }
    if hide_static
        && !signal.is_clock_without_loading()
        && signal.is_static_if_loaded().unwrap_or(false)
    {
        return false;
    }
    true
}

fn subtree_signal_matches(signal: &WaveSignal, filter: &str, hide_static: bool) -> bool {
    signal_matches(signal, filter, hide_static)
        || signal
            .children
            .iter()
            .any(|child| subtree_signal_matches(child, filter, hide_static))
        || (!filter.is_empty() && bit_child_matches_filter(signal, filter, hide_static))
}

fn count_matching_signals(
    group: &WaveGroup,
    filter: &str,
    hide_static: bool,
    expanded_groups: Option<&HashSet<String>>,
    ancestor_expanded: bool,
) -> usize {
    let self_expanded = ancestor_expanded
        && (!filter.is_empty() || expanded_groups.is_none_or(|set| set.contains(&group.id)));
    let direct = group
        .signals
        .iter()
        .filter(|sig| {
            if !self_expanded && filter.is_empty() && !sig.is_loaded() {
                true
            } else {
                subtree_signal_matches(sig, filter, hide_static)
            }
        })
        .count();
    let nested: usize = group
        .subgroups
        .iter()
        .map(|sub| count_matching_signals(sub, filter, hide_static, expanded_groups, self_expanded))
        .sum();
    direct + nested
}

/// Workspace-wide simulation state shared between `WorkspaceShell`, `SimulationPanel`,
/// `ProjectPanel`, and `ProjectSummaryPanel`.
#[derive(Clone, Debug, Default)]
pub(crate) struct SimulationModel {
    pub(crate) run_id: u64,
    pub(crate) run_state: SimulationRunState,
    pub(crate) last_config: Option<SimulationJobConfig>,
    pub(crate) preferred_simulator: Option<Simulator>,
    pub(crate) tests: Vec<TestEntry>,
    pub(crate) selected_test: Option<usize>,
    pub(crate) viewport: WaveformViewport,
    pub(crate) saved_layouts: HashMap<String, SavedWaveformLayout>,
    pub(crate) layouts_loaded_for_root: Option<PathBuf>,
    pub(crate) waveform_index_sig: Option<(usize, u64)>,
    pub(crate) waveform_index_inflight_sig: Option<(usize, u64)>,
    pub(crate) console_filter: ConsoleFilter,
    pub(crate) console_line_wrap: bool,
    pub(crate) run_log: Vec<String>,
}

impl SimulationModel {
    pub(crate) fn begin_run(&mut self, config: SimulationJobConfig) {
        self.run_id = self.run_id.wrapping_add(1);
        self.run_state = SimulationRunState::Running {
            title: config.status_title(),
        };
        self.last_config = Some(config);
        self.tests.clear();
        self.selected_test = None;
        self.run_log.clear();
    }

    pub(crate) fn ensure_layouts_loaded(&mut self, project_root: Option<&Path>) {
        let Some(root) = project_root else {
            return;
        };
        if self.layouts_loaded_for_root.as_deref() == Some(root) {
            return;
        }
        let disk_layouts = load_saved_layouts_file(root);
        for (key, layout) in disk_layouts {
            self.saved_layouts.entry(key).or_insert(layout);
        }
        self.layouts_loaded_for_root = Some(root.to_path_buf());
    }

    pub(crate) fn persist_selected_layout(&mut self, project_root: Option<&Path>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let key = layout_key_for_entry(entry, project_root);
        let layout = self.viewport.to_saved_layout();
        self.saved_layouts.insert(key, layout);
        if let Some(root) = project_root {
            let _ = save_layouts_file(root, &self.saved_layouts);
        }
    }

    pub(crate) fn saved_layout_for_entry(
        &mut self,
        entry: &TestEntry,
        project_root: Option<&Path>,
    ) -> Option<SavedWaveformLayout> {
        self.ensure_layouts_loaded(project_root);
        let key = layout_key_for_entry(entry, project_root);
        self.saved_layouts
            .get(&key)
            .or_else(|| self.saved_layouts.get(&entry.key))
            .cloned()
    }

    pub(crate) fn push_report(&mut self, report: TestReport) -> (usize, bool) {
        let failed = matches!(report.status, TestStatus::Failed | TestStatus::Errored);
        let entry = TestEntry::from_report(report);
        let idx = self.tests.len();
        self.tests.push(entry);

        // Auto-select the first test, or jump to the first failing test as soon as one arrives.
        let selection_changed = match self.selected_test {
            None => {
                self.selected_test = Some(idx);
                true
            }
            Some(current) => {
                let current_failed = self.tests.get(current).is_some_and(|e| {
                    matches!(e.report.status, TestStatus::Failed | TestStatus::Errored)
                });
                if failed && !current_failed {
                    self.selected_test = Some(idx);
                    true
                } else {
                    false
                }
            }
        };
        (idx, selection_changed)
    }

    pub(crate) fn push_captured_report(&mut self, report: TestReport) -> usize {
        let label = report.name.clone();
        let entry = TestEntry::from_report(report);
        let idx = self.tests.len();
        self.tests.push(entry);
        self.selected_test = Some(idx);
        if matches!(
            self.run_state,
            SimulationRunState::Idle | SimulationRunState::Cancelled
        ) {
            self.run_state = SimulationRunState::Finished {
                summary: label,
                success: true,
            };
        }
        idx
    }

    pub(crate) fn selected_entry(&self) -> Option<&TestEntry> {
        self.selected_test.and_then(|idx| self.tests.get(idx))
    }

    pub(crate) fn selected_waveform(&self) -> Option<&Arc<LoadedWaveform>> {
        match &self.selected_entry()?.waveform {
            WaveformLoadState::Loaded(wave) => Some(wave),
            _ => None,
        }
    }

    pub(crate) fn counts(&self) -> (usize, usize, usize, usize) {
        let mut passed = 0;
        let mut failed = 0;
        let mut errored = 0;
        let mut skipped = 0;
        for entry in &self.tests {
            match entry.report.status {
                TestStatus::Passed | TestStatus::ExpectedFailure => passed += 1,
                TestStatus::Failed => failed += 1,
                TestStatus::Errored => errored += 1,
                TestStatus::Skipped => skipped += 1,
            }
        }
        (passed, failed, errored, skipped)
    }

    pub(crate) fn file_status(&self, path: &Path) -> Option<TestStatus> {
        let mut combined: Option<TestStatus> = None;
        for entry in &self.tests {
            if entry.report.file != path {
                continue;
            }
            combined = Some(match (combined, entry.report.status) {
                (_, TestStatus::Errored) | (Some(TestStatus::Errored), _) => TestStatus::Errored,
                (_, TestStatus::Failed) | (Some(TestStatus::Failed), _) => TestStatus::Failed,
                (_, TestStatus::Passed | TestStatus::ExpectedFailure) => TestStatus::Passed,
                (Some(prev), _) => prev,
                (None, status) => status,
            });
        }
        combined
    }
}

static COCOTB_TS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\d+(?:\.\d+)?)\s*(fs|ps|ns|us|µs|ms|s)\b").unwrap());
static SV_TIME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\bat\s+|@\s*)(\d+(?:\.\d+)?)\s*(?:\((1(?:fs|ps|ns|us|ms|s))\)|(fs|ps|ns|us|µs|ms|s))",
    )
    .unwrap()
});
static PY_LOC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"File "([^"]+)", line (\d+)"#).unwrap());
static SV_LOC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|[\s:])((?:[A-Za-z]:)?[^\s:"]+\.(?:sv|v|svh|vh)):(\d+)(?::\d+)?:"#).unwrap()
});

fn parse_console_location(line: &str) -> Option<(PathBuf, u32)> {
    if let Some(caps) = PY_LOC_RE.captures(line) {
        let line_num = caps[2].parse::<u32>().ok()?;
        return Some((PathBuf::from(&caps[1]), line_num));
    }
    if let Some(caps) = SV_LOC_RE.captures(line) {
        let line_num = caps[2].parse::<u32>().ok()?;
        return Some((PathBuf::from(&caps[1]), line_num));
    }
    None
}

pub(crate) fn parse_timestamp_ps(line: &str) -> Option<u64> {
    if let Some(caps) = COCOTB_TS_RE.captures(line) {
        let val: f64 = caps[1].parse().ok()?;
        return scale_to_ps(val, &caps[2]);
    }
    if let Some(caps) = SV_TIME_RE.captures(line) {
        let val: f64 = caps[1].parse().ok()?;
        let unit = caps
            .get(2)
            .map(|m| m.as_str().trim_start_matches('1'))
            .or_else(|| caps.get(3).map(|m| m.as_str()))?;
        return scale_to_ps(val, unit);
    }
    None
}

fn scale_to_ps(value: f64, unit: &str) -> Option<u64> {
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let mult = match unit {
        "fs" => 0.001,
        "ps" => 1.0,
        "ns" => 1_000.0,
        "us" | "µs" => 1_000_000.0,
        "ms" => 1_000_000_000.0,
        "s" => 1_000_000_000_000.0,
        _ => return None,
    };
    Some((value * mult).round() as u64)
}

pub(crate) fn parse_console_lines(report: &TestReport) -> Vec<ConsoleLine> {
    let mut lines = Vec::new();
    for raw in report.output.lines() {
        let timestamp_ps = parse_timestamp_ps(raw);
        let severity = classify_console_line(raw);
        let location = parse_console_location(raw);
        lines.push(ConsoleLine {
            text: raw.to_owned(),
            timestamp_ps,
            severity,
            location,
        });
    }
    if lines.is_empty() {
        if let Some(message) = &report.message {
            let timestamp_ps = (report.sim_time_ps > 0).then_some(report.sim_time_ps);
            for (index, raw) in message.lines().enumerate() {
                lines.push(ConsoleLine {
                    text: raw.to_owned(),
                    timestamp_ps: (index == 0).then_some(timestamp_ps).flatten(),
                    severity: ConsoleSeverity::Error,
                    location: if index == 0 {
                        report.location.clone()
                    } else {
                        parse_console_location(raw)
                    },
                });
            }
        }
        if let Some(traceback) = &report.traceback {
            for raw in traceback.lines() {
                let location = parse_console_location(raw);
                lines.push(ConsoleLine {
                    text: raw.to_owned(),
                    timestamp_ps: None,
                    severity: ConsoleSeverity::Error,
                    location,
                });
            }
        }
    }
    lines
}

fn classify_console_line(line: &str) -> ConsoleSeverity {
    let upper = line.to_ascii_uppercase();
    if upper.contains("ERROR")
        || upper.contains("FAILED")
        || upper.contains("FATAL")
        || upper.contains("ASSERTIONERROR")
        || upper.contains("TRACEBACK")
    {
        ConsoleSeverity::Error
    } else if upper.contains("WARNING") || upper.contains("WARN") {
        ConsoleSeverity::Warning
    } else if upper.contains("PASSED") || upper.contains(" PASS") {
        ConsoleSeverity::Pass
    } else if upper.contains("INFO") {
        ConsoleSeverity::Info
    } else {
        ConsoleSeverity::Normal
    }
}

/// Extracts `@cocotb.test` function names and line numbers from a Python testbench source file.
pub(crate) fn extract_python_test_functions(text: &str) -> Vec<(String, usize)> {
    let mut results = Vec::new();
    let mut saw_cocotb_decorator = false;
    for (line_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('@') {
            if trimmed.contains("cocotb.test") {
                saw_cocotb_decorator = true;
            }
            continue;
        }
        if saw_cocotb_decorator {
            let rest = trimmed
                .strip_prefix("async def ")
                .or_else(|| trimmed.strip_prefix("def "));
            if let Some(rest) = rest {
                let name: String = rest
                    .chars()
                    .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_')
                    .collect();
                if !name.is_empty() {
                    results.push((name, line_idx));
                }
            }
            saw_cocotb_decorator = false;
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cocotb_and_sv_timestamps_in_console_lines() {
        assert_eq!(
            parse_timestamp_ps("    60.00ns INFO     cocotb.top  io_led[0] = 0x5a"),
            Some(60_000)
        );
        assert_eq!(
            parse_timestamp_ps("     0.50us INFO     something"),
            Some(500_000)
        );
        assert_eq!(
            parse_timestamp_ps("counter_tb.sv:24: $finish called at 10000 (1ps)"),
            Some(10_000)
        );
        assert_eq!(
            parse_timestamp_ps("- Verilator: $finish at 25ns; walltime 0.001 s"),
            Some(25_000)
        );
        assert_eq!(parse_timestamp_ps("plain print output"), None);
    }

    #[test]
    fn parses_python_and_systemverilog_console_locations() {
        assert_eq!(
            parse_console_location(r#"  File "/proj/tests/test_a.py", line 14, in test_a"#),
            Some((PathBuf::from("/proj/tests/test_a.py"), 14))
        );
        assert_eq!(
            parse_console_location("counter_tb.sv:22: $finish called at 20000 (1ps)"),
            Some((PathBuf::from("counter_tb.sv"), 22))
        );
        assert_eq!(
            parse_console_location("%Error: /proj/tests/counter_tb.v:18:9: syntax error"),
            Some((PathBuf::from("/proj/tests/counter_tb.v"), 18))
        );
        assert_eq!(parse_console_location("plain log line"), None);
    }

    #[test]
    fn viewport_zoom_pan_and_delta_math_work() {
        let mut vp = WaveformViewport {
            end_time_ps: 100_000,
            ..Default::default()
        };
        vp.fit_to_duration();
        assert_eq!(vp.view_start_ps, 0.0);
        assert!(vp.view_end_ps >= 100_000.0);

        let before_span = vp.visible_span_ps();
        vp.zoom_around(0.5, 0.5);
        assert!((vp.visible_span_ps() - before_span * 0.5).abs() < 1.0);

        vp.cursor_ps = Some(15_000);
        vp.ref_cursor_ps = Some(35_000);
        assert_eq!(
            vp.delta_label(Some(10_000)).as_deref(),
            Some("Δt 20 ns (2 cyc)")
        );
    }

    #[test]
    fn extracts_python_test_functions_from_decorators() {
        let src = r#"
import cocotb
import alchitry

@alchitry.target("counter", SIZE=4)
@cocotb.test()
async def counts_and_wraps(dut):
    pass

@cocotb.test()
@cocotb.parametrize(x=[1, 2])
async def param_case(dut, x):
    pass

def helper():
    pass
"#;
        let funcs = extract_python_test_functions(src);
        assert_eq!(
            funcs,
            vec![
                ("counts_and_wraps".to_owned(), 6),
                ("param_case".to_owned(), 11),
            ]
        );
    }

    fn make_signal(
        id: &str,
        name: &str,
        full_path: &str,
        is_clock: bool,
        is_static: bool,
        children: Vec<WaveSignal>,
    ) -> WaveSignal {
        let transitions = if is_static {
            vec![alchitry_waveform::Transition {
                time_ps: 0,
                value: alchitry_waveform::SignalValueKind::from_u64(0, 8),
            }]
        } else {
            vec![
                alchitry_waveform::Transition {
                    time_ps: 0,
                    value: alchitry_waveform::SignalValueKind::from_u64(0, 8),
                },
                alchitry_waveform::Transition {
                    time_ps: 10,
                    value: alchitry_waveform::SignalValueKind::from_u64(1, 8),
                },
            ]
        };
        WaveSignal {
            id: id.to_owned(),
            name: name.to_owned(),
            full_path: full_path.to_owned(),
            bits: 8,
            signed: false,
            role: alchitry_waveform::SignalRole::Internal,
            is_clock,
            default_radix: ValueRadix::Hex,
            transitions: transitions.into(),
            children,
        }
    }

    fn sample_waveform() -> LoadedWaveform {
        let clk = make_signal("clk", "clk", "top.clk", true, true, Vec::new());
        let static_rst = make_signal("rst", "rst", "top.rst", false, true, Vec::new());
        let child_sig = make_signal("bus_0", "bus[0]", "top.bus[0]", false, false, Vec::new());
        let bus = make_signal("bus", "bus", "top.bus", false, false, vec![child_sig]);
        let internal_sig = make_signal("cnt", "counter", "top.counter", false, false, Vec::new());
        let sub_sig = make_signal(
            "sub_rx",
            "rx_data",
            "top.uart.rx_data",
            false,
            false,
            Vec::new(),
        );

        LoadedWaveform {
            start_time_ps: 0,
            end_time_ps: 100_000,
            clock_period_ps: Some(10_000),
            clock_rising_edges_ps: Vec::new(),
            groups: vec![
                WaveGroup {
                    id: "ports".to_owned(),
                    label: "Ports".to_owned(),
                    default_expanded: true,
                    signals: vec![clk, static_rst, bus],
                    subgroups: Vec::new(),
                },
                WaveGroup {
                    id: "internal".to_owned(),
                    label: "Internal".to_owned(),
                    default_expanded: false,
                    signals: vec![internal_sig],
                    subgroups: Vec::new(),
                },
                WaveGroup {
                    id: "submodules".to_owned(),
                    label: "Submodules".to_owned(),
                    default_expanded: false,
                    signals: Vec::new(),
                    subgroups: vec![WaveGroup {
                        id: "submodules.uart".to_owned(),
                        label: "uart".to_owned(),
                        default_expanded: false,
                        signals: vec![sub_sig],
                        subgroups: Vec::new(),
                    }],
                },
            ],
            trigger_marker: None,
            overflow_gaps: Vec::new(),
        }
    }

    fn make_report(file: &str, name: &str, status: TestStatus) -> TestReport {
        TestReport {
            file: PathBuf::from(file),
            name: name.to_owned(),
            kind: alchitry_sim::TestKind::Python,
            status,
            message: None,
            traceback: None,
            location: None,
            sim_time_ps: 0,
            wall_ms: 1,
            waveform: None,
            output: String::new(),
            target_module: None,
            ports: Vec::new(),
            name_map: None,
        }
    }

    #[test]
    fn flatten_visible_rows_respects_scope_hide_static_filter_and_depth() {
        let wave = sample_waveform();
        let mut vp = WaveformViewport::default();
        vp.sync_for_waveform(&wave, None);

        // Ports scope only shows Ports group; hide_static drops non-clock static signals but keeps static clocks.
        vp.hide_static = true;
        let rows = flatten_visible_rows(&wave, &vp);
        let ids: Vec<(&str, usize)> = rows
            .iter()
            .map(|row| match row {
                VisibleRow::GroupHeader { id, depth, .. } => (id.as_str(), *depth),
                VisibleRow::Signal { signal, depth, .. } => (signal.id.as_str(), *depth),
            })
            .collect();
        assert_eq!(ids, vec![("ports", 0), ("clk", 1), ("bus", 1)]);

        // WithInternal adds internal group; All adds submodules and nested subgroups.
        vp.hide_static = false;
        vp.set_scope_filter(SignalScopeFilter::WithInternal, Some(&wave));
        let with_int = flatten_visible_rows(&wave, &vp);
        assert!(
            with_int
                .iter()
                .any(|r| matches!(r, VisibleRow::Signal { signal, .. } if signal.id == "cnt"))
        );
        assert!(
            !with_int
                .iter()
                .any(|r| matches!(r, VisibleRow::GroupHeader { id, .. } if id == "submodules"))
        );

        vp.set_scope_filter(SignalScopeFilter::All, Some(&wave));
        let all_rows = flatten_visible_rows(&wave, &vp);
        assert!(all_rows.iter().any(
            |r| matches!(r, VisibleRow::Signal { signal, depth: 2, .. } if signal.id == "sub_rx")
        ));

        // Case-insensitive signal_filter ignores scope, auto-expands matching ancestors, and prunes non-matching groups.
        vp.set_scope_filter(SignalScopeFilter::Ports, Some(&wave));
        vp.signal_filter = "RX_DATA".to_owned();
        let filtered = flatten_visible_rows(&wave, &vp);
        let filtered_ids: Vec<(&str, usize)> = filtered
            .iter()
            .map(|row| match row {
                VisibleRow::GroupHeader { id, depth, .. } => (id.as_str(), *depth),
                VisibleRow::Signal { signal, depth, .. } => (signal.id.as_str(), *depth),
            })
            .collect();
        assert_eq!(
            filtered_ids,
            vec![("submodules", 0), ("submodules.uart", 1), ("sub_rx", 2)]
        );

        // Filtering for a child signal auto-expands its parent signal row.
        vp.signal_filter = "bus[0]".to_owned();
        let child_filtered = flatten_visible_rows(&wave, &vp);
        let child_ids: Vec<(&str, usize)> = child_filtered
            .iter()
            .map(|row| match row {
                VisibleRow::GroupHeader { id, depth, .. } => (id.as_str(), *depth),
                VisibleRow::Signal { signal, depth, .. } => (signal.id.as_str(), *depth),
            })
            .collect();
        assert_eq!(child_ids, vec![("ports", 0), ("bus", 1), ("bus_0", 2)]);
    }

    #[test]
    fn testbench_promoted_dut_group_visible_under_default_ports_filter() {
        let wave = LoadedWaveform {
            start_time_ps: 0,
            end_time_ps: 100,
            clock_period_ps: None,
            clock_rising_edges_ps: Vec::new(),
            groups: vec![
                WaveGroup {
                    id: "top".to_owned(),
                    label: "Testbench (tb)".to_owned(),
                    default_expanded: true,
                    signals: vec![make_signal(
                        "tb_clk",
                        "clk",
                        "tb.clk",
                        true,
                        false,
                        Vec::new(),
                    )],
                    subgroups: Vec::new(),
                },
                WaveGroup {
                    id: "sub/dut".to_owned(),
                    label: "dut".to_owned(),
                    default_expanded: true,
                    signals: vec![make_signal(
                        "dut_led",
                        "led",
                        "tb.dut.led",
                        false,
                        false,
                        Vec::new(),
                    )],
                    subgroups: Vec::new(),
                },
            ],
            trigger_marker: None,
            overflow_gaps: Vec::new(),
        };
        let mut vp = WaveformViewport::default();
        vp.sync_for_waveform_with_layout(&wave, None, Some("tb".to_owned()), None);
        assert_eq!(vp.scope_filter, SignalScopeFilter::Ports);
        let rows = flatten_visible_rows(&wave, &vp);
        assert!(
            rows.iter()
                .any(|r| matches!(r, VisibleRow::GroupHeader { id, .. } if id == "sub/dut")),
            "promoted DUT group should be visible by default"
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r, VisibleRow::Signal { signal, .. } if signal.id == "dut_led")),
            "promoted DUT signals should be expanded when default_expanded is true"
        );
    }

    #[test]
    fn simulation_model_tracks_runs_auto_selection_counts_and_file_status_precedence() {
        let mut model = SimulationModel::default();
        model.begin_run(SimulationJobConfig::all());
        assert_eq!(model.run_id, 1);
        assert!(matches!(
            model.run_state,
            SimulationRunState::Running { .. }
        ));

        // First test auto-selects; first failing test overrides passing selection; subsequent failure keeps first failure.
        let (idx0, changed0) = model.push_report(make_report("a.py", "t1", TestStatus::Passed));
        assert_eq!((idx0, changed0), (0, true));
        assert_eq!(model.selected_test, Some(0));

        let (idx1, changed1) = model.push_report(make_report("a.py", "t2", TestStatus::Failed));
        assert_eq!((idx1, changed1), (1, true));
        assert_eq!(model.selected_test, Some(1));

        let (idx2, changed2) = model.push_report(make_report("a.py", "t3", TestStatus::Errored));
        assert_eq!((idx2, changed2), (2, false));
        assert_eq!(model.selected_test, Some(1));

        model.push_report(make_report("b.py", "t4", TestStatus::Skipped));
        model.push_report(make_report("b.py", "t5", TestStatus::ExpectedFailure));

        assert_eq!(model.counts(), (2, 1, 1, 1));
        assert_eq!(
            model.file_status(Path::new("a.py")),
            Some(TestStatus::Errored)
        );
        assert_eq!(
            model.file_status(Path::new("b.py")),
            Some(TestStatus::Passed)
        );
        assert_eq!(model.file_status(Path::new("missing.py")), None);
    }

    #[test]
    fn waveform_viewport_coords_pan_jump_radix_and_delta_edge_cases() {
        let mut vp = WaveformViewport {
            end_time_ps: 100_000,
            view_start_ps: 10_000.0,
            view_end_ps: 30_000.0,
            ..Default::default()
        };
        assert_eq!(vp.time_to_x(20_000.0, 0.0), 0.0);
        assert_eq!(vp.x_to_time_ps(50.0, 0.0), 0);
        assert!((vp.time_to_x(20_000.0, 200.0) - 100.0).abs() < 1e-3);
        assert_eq!(vp.x_to_time_ps(100.0, 200.0), 20_000);

        // Pan right (drag left => negative dx_px moves viewport forward).
        vp.pan_by_pixels(-100.0, 200.0);
        assert!((vp.view_start_ps - 20_000.0).abs() < 1e-3);
        assert!((vp.view_end_ps - 40_000.0).abs() < 1e-3);

        // jump_to_time recenters when outside visible span and clamps to end_time_ps.
        vp.jump_to_time(200_000);
        assert_eq!(vp.cursor_ps, Some(100_000));
        assert!(vp.view_start_ps <= 100_000.0 && 100_000.0 <= vp.view_end_ps);

        // Radix precedence: per-signal override > global > signal default.
        let sig = make_signal("s", "s", "top.s", false, false, Vec::new());
        assert_eq!(vp.effective_radix(&sig), ValueRadix::Hex);
        vp.global_radix = Some(ValueRadix::UnsignedDec);
        assert_eq!(vp.effective_radix(&sig), ValueRadix::UnsignedDec);
        vp.radix_overrides
            .insert("s".to_owned(), ValueRadix::Binary);
        assert_eq!(vp.effective_radix(&sig), ValueRadix::Binary);

        // delta_label with fractional cycles and without clock period.
        vp.cursor_ps = Some(15_000);
        vp.ref_cursor_ps = Some(30_000);
        assert_eq!(
            vp.delta_label(Some(10_000)).as_deref(),
            Some("Δt 15 ns (1.5 cyc)")
        );
        assert_eq!(vp.delta_label(None).as_deref(), Some("Δt 15 ns"));
        vp.ref_cursor_ps = None;
        assert_eq!(vp.delta_label(Some(10_000)), None);

        // Rolling non-zero start window: time_bounds, is_showing_full_span, roll_to_end, clamp_to_bounds.
        let mut rolling = WaveformViewport {
            start_time_ps: 50_000,
            end_time_ps: 150_000,
            ..Default::default()
        };
        assert_eq!(rolling.time_bounds(), (50_000.0, 150_000.0, 100_000.0));
        rolling.fit_to_duration();
        assert!(rolling.is_showing_full_span());
        rolling.roll_to_end(20_000.0);
        assert!(!rolling.is_showing_full_span());
        assert!((rolling.visible_span_ps() - 20_000.0).abs() < 1e-3);
        assert!(rolling.view_end_ps > 150_000.0);

        // Clamping brings out-of-range left/right windows back inside valid bounds.
        rolling.view_start_ps = 0.0;
        rolling.view_end_ps = 20_000.0;
        rolling.clamp_to_bounds();
        assert_eq!(rolling.view_start_ps, 50_000.0);
        assert_eq!(rolling.view_end_ps, 70_000.0);
    }

    #[test]
    fn parse_console_lines_and_scale_to_ps_handle_output_fallback_and_units() {
        assert_eq!(scale_to_ps(2000.0, "fs"), Some(2));
        assert_eq!(scale_to_ps(1.5, "us"), Some(1_500_000));
        assert_eq!(scale_to_ps(1.0, "ms"), Some(1_000_000_000));
        assert_eq!(scale_to_ps(-1.0, "ns"), None);
        assert_eq!(scale_to_ps(f64::NAN, "ns"), None);
        assert_eq!(scale_to_ps(1.0, "bogus"), None);

        let mut report = make_report("t.py", "fail_case", TestStatus::Failed);
        report.message = Some("AssertionError: mismatch".to_owned());
        report.traceback = Some(r#"  File "t.py", line 9, in fail_case"#.to_owned());
        report.sim_time_ps = 42_000;
        let lines = parse_console_lines(&report);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].severity, ConsoleSeverity::Error);
        assert_eq!(lines[0].timestamp_ps, Some(42_000));
        assert_eq!(lines[1].location, Some((PathBuf::from("t.py"), 9)));

        report.output = "10ns INFO starting\n20ns WARNING check\n30ns PASSED ok".to_owned();
        let out_lines = parse_console_lines(&report);
        assert_eq!(out_lines.len(), 3);
        assert_eq!(out_lines[0].severity, ConsoleSeverity::Info);
        assert_eq!(out_lines[1].severity, ConsoleSeverity::Warning);
        assert_eq!(out_lines[2].severity, ConsoleSeverity::Pass);
    }

    #[test]
    fn pinning_reordering_and_pinned_group_flattening_work() {
        let wave = sample_waveform();
        let mut vp = WaveformViewport::default();
        vp.sync_for_waveform(&wave, None);
        vp.scope_filter = SignalScopeFilter::Ports;
        vp.hide_static = true;

        // Pin a submodule signal and a static port signal; both should appear at top in Pinned
        // even under Ports scope and hide_static.
        assert!(vp.pin_signal("sub_rx"));
        assert!(!vp.pin_signal("sub_rx")); // duplicate pin is a no-op
        assert!(vp.pin_signal("rst"));
        assert!(vp.pin_signal("bus"));
        assert_eq!(vp.pinned_signals, vec!["sub_rx", "rst", "bus"]);

        // Reorder with move_up / move_down / reorder_pinned_to_slot.
        assert!(vp.move_pinned_up(2));
        assert_eq!(vp.pinned_signals, vec!["sub_rx", "bus", "rst"]);
        assert!(vp.move_pinned_down(0));
        assert_eq!(vp.pinned_signals, vec!["bus", "sub_rx", "rst"]);
        assert!(vp.reorder_pinned_to_slot(2, 0));
        assert_eq!(vp.pinned_signals, vec!["rst", "bus", "sub_rx"]);

        let rows = flatten_visible_rows(&wave, &vp);
        let pinned_prefix: Vec<(&str, Option<usize>)> = rows
            .iter()
            .take(4)
            .map(|r| match r {
                VisibleRow::GroupHeader { id, .. } => (id.as_str(), None),
                VisibleRow::Signal {
                    signal,
                    pinned_index,
                    ..
                } => (signal.id.as_str(), *pinned_index),
            })
            .collect();
        assert_eq!(
            pinned_prefix,
            vec![
                (PINNED_GROUP_ID, None),
                ("rst", Some(0)),
                ("bus", Some(1)),
                ("sub_rx", Some(2)),
            ]
        );

        assert!(!vp.toggle_pin("bus"));
        assert_eq!(vp.pinned_signals, vec!["rst", "sub_rx"]);
    }

    #[test]
    fn saved_waveform_layouts_round_trip_to_disk() {
        let wave = sample_waveform();
        let mut vp = WaveformViewport::default();
        vp.sync_for_waveform(&wave, None);
        vp.pin_signal("cnt");
        vp.pin_signal("bus");
        vp.radix_overrides
            .insert("bus".to_owned(), ValueRadix::Binary);
        vp.global_radix = Some(ValueRadix::UnsignedDec);
        vp.scope_filter = SignalScopeFilter::WithInternal;
        vp.hide_static = true;
        vp.expanded_groups.insert("internal".to_owned());

        let layout = vp.to_saved_layout();
        let temp_root = std::env::temp_dir().join(format!(
            "alchitry-waveform-layout-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&temp_root);
        let mut map = HashMap::new();
        map.insert("testbench/test_a.py::case_one".to_owned(), layout.clone());
        save_layouts_file(&temp_root, &map).expect("save layout json");

        let loaded = load_saved_layouts_file(&temp_root);
        let restored = loaded
            .get("testbench/test_a.py::case_one")
            .expect("expected saved layout entry");
        assert_eq!(*restored, layout);

        let mut vp2 = WaveformViewport::default();
        vp2.sync_for_waveform_with_layout(
            &wave,
            Some(20_000),
            Some("top".to_owned()),
            Some(restored),
        );
        assert_eq!(vp2.pinned_signals, vec!["cnt", "bus"]);
        assert_eq!(vp2.radix_overrides.get("bus"), Some(&ValueRadix::Binary));
        assert_eq!(vp2.global_radix, Some(ValueRadix::UnsignedDec));
        assert_eq!(vp2.scope_filter, SignalScopeFilter::WithInternal);
        assert!(vp2.hide_static);
        assert!(vp2.expanded_groups.contains("internal"));
        assert_eq!(vp2.cursor_ps, Some(20_000));

        let _ = fs::remove_dir_all(&temp_root);
    }

    #[test]
    fn expands_multibit_signals_into_bits_with_pinning_filtering_and_cache() {
        let mut led = make_signal("ports/led", "led", "top.led", false, false, Vec::new());
        led.bits = 4;
        led.transitions = vec![
            alchitry_waveform::Transition {
                time_ps: 0,
                value: SignalValueKind::bits("0101"),
            },
            alchitry_waveform::Transition {
                time_ps: 10_000,
                value: SignalValueKind::bits("1010"),
            },
        ]
        .into();
        let wave = Arc::new(LoadedWaveform {
            start_time_ps: 0,
            end_time_ps: 20_000,
            clock_period_ps: Some(10_000),
            clock_rising_edges_ps: Vec::new(),
            groups: vec![WaveGroup {
                id: "ports".to_owned(),
                label: "Ports".to_owned(),
                default_expanded: true,
                signals: vec![led],
                subgroups: Vec::new(),
            }],
            trigger_marker: None,
            overflow_gaps: Vec::new(),
        });

        let mut vp = WaveformViewport::default();
        vp.sync_for_waveform(&wave, None);
        let mut cache = ExpandedBitsCache::default();

        // Collapsed by default, but `has_children` is true so the UI renders an expand chevron.
        let rows = flatten_visible_rows_cached(&wave, &vp, &mut cache);
        assert_eq!(rows.len(), 2); // group header + led
        match &rows[1] {
            VisibleRow::Signal {
                signal,
                has_children,
                expanded,
                ..
            } => {
                assert_eq!(signal.id, "ports/led");
                assert!(*has_children);
                assert!(!*expanded);
            }
            _ => panic!("expected led signal row"),
        }

        // Expanding reveals bits [0]..[3] with 1-bit Binary rows and no enum table.
        vp.expanded_signals.insert("ports/led".to_owned());
        let rows = flatten_visible_rows_cached(&wave, &vp, &mut cache);
        let ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| match r {
                VisibleRow::Signal { signal, .. } => Some(signal.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                "ports/led",
                "ports/led/[0]",
                "ports/led/[1]",
                "ports/led/[2]",
                "ports/led/[3]",
            ]
        );
        for row in &rows[2..] {
            match row {
                VisibleRow::Signal {
                    signal,
                    has_children,
                    radix,
                    enum_table,
                    ..
                } => {
                    assert_eq!(signal.bits, 1);
                    assert!(!*has_children);
                    assert_eq!(*radix, ValueRadix::Binary);
                    assert!(enum_table.is_none());
                }
                _ => panic!("expected bit signal row"),
            }
        }

        // Individual bits can be resolved by ID and pinned even when the parent is collapsed.
        vp.expanded_signals.remove("ports/led");
        let bit2 = find_signal_by_id(&wave, "ports/led/[2]").expect("resolve bit 2");
        assert_eq!(bit2.name, "led[2]");
        assert_eq!(
            bit2.value_at(0),
            Some(SignalValueKind::Bit(alchitry_waveform::BitState::One))
        );
        assert_eq!(
            bit2.value_at(10_000),
            Some(SignalValueKind::Bit(alchitry_waveform::BitState::Zero))
        );
        vp.pin_signal("ports/led/[2]");
        let pinned_rows = flatten_visible_rows_cached(&wave, &vp, &mut cache);
        assert!(pinned_rows.iter().any(|r| matches!(
            r,
            VisibleRow::Signal {
                signal,
                pinned_index: Some(0),
                ..
            } if signal.id == "ports/led/[2]"
        )));

        // Filtering by parent name ("led") does NOT auto-expand all bits, while filtering
        // directly for a specific bit ("led[3]") auto-expands `led` and shows `led[3]`.
        vp.pinned_signals.clear();
        vp.signal_filter = "led".to_owned();
        let filtered_parent = flatten_visible_rows_cached(&wave, &vp, &mut cache);
        assert_eq!(
            filtered_parent
                .iter()
                .filter(|r| matches!(r, VisibleRow::Signal { .. }))
                .count(),
            1
        );

        vp.signal_filter = "led[3]".to_owned();
        let filtered_bit = flatten_visible_rows_cached(&wave, &vp, &mut cache);
        let bit_ids: Vec<&str> = filtered_bit
            .iter()
            .filter_map(|r| match r {
                VisibleRow::Signal { signal, .. } => Some(signal.id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(bit_ids, vec!["ports/led", "ports/led/[3]"]);

        // Digit-only filter `"0"` must NOT match or auto-expand `"led"` (which has no digit in its name).
        vp.signal_filter = "0".to_owned();
        let digit_filtered = flatten_visible_rows_cached(&wave, &vp, &mut cache);
        assert!(digit_filtered.is_empty());

        // When `hide_static` is on and only bit 0 toggles while bit 3 is static,
        // filtering for `"led[3]"` must not expand `led` with zero visible children.
        let mut partial_led = make_signal("ports/led", "led", "top.led", false, false, Vec::new());
        partial_led.bits = 4;
        partial_led.transitions = vec![
            alchitry_waveform::Transition {
                time_ps: 0,
                value: SignalValueKind::bits("0000"),
            },
            alchitry_waveform::Transition {
                time_ps: 10_000,
                value: SignalValueKind::bits("0001"),
            },
        ]
        .into();
        let partial_wave = Arc::new(LoadedWaveform {
            start_time_ps: 0,
            end_time_ps: 20_000,
            clock_period_ps: Some(10_000),
            clock_rising_edges_ps: Vec::new(),
            groups: vec![WaveGroup {
                id: "ports".to_owned(),
                label: "Ports".to_owned(),
                default_expanded: true,
                signals: vec![partial_led],
                subgroups: Vec::new(),
            }],
            trigger_marker: None,
            overflow_gaps: Vec::new(),
        });
        vp.hide_static = true;
        vp.signal_filter = "led[3]".to_owned();
        assert!(flatten_visible_rows_cached(&partial_wave, &vp, &mut cache).is_empty());
        vp.signal_filter = "led[0]".to_owned();
        let active_bit_rows = flatten_visible_rows_cached(&partial_wave, &vp, &mut cache);
        assert_eq!(active_bit_rows.len(), 3); // group header + led + led[0]

        // Pinning a 1-bit slice of a 2-bit signal bound to a 2-state `{0, 1}` enum must NOT
        // inherit the parent's EnumStateTable or ValueRadix::Enum.
        let sv_src = "module fsm_two (\n    input logic clk,\n    output logic [1:0] mode\n);\n    typedef enum logic [1:0] { IDLE = 2'b00, RUN = 2'b01 } mode_t;\n    mode_t mode;\nendmodule\n";
        let wf_index =
            ProjectWaveformIndex::from_sources(&[super::super::analysis::SourceDocRef {
                id: alchitry_diagnostics::FileId(1),
                path: Path::new("source/fsm_two.sv"),
                language: alchitry_project::Language::SystemVerilog,
                text: sv_src,
            }]);
        let mut mode_sig = make_signal(
            "ports/mode",
            "mode",
            "fsm_two.mode",
            false,
            false,
            Vec::new(),
        );
        mode_sig.bits = 2;
        mode_sig.transitions = vec![
            alchitry_waveform::Transition {
                time_ps: 0,
                value: SignalValueKind::bits("00"),
            },
            alchitry_waveform::Transition {
                time_ps: 10_000,
                value: SignalValueKind::bits("01"),
            },
        ]
        .into();
        let enum_wave = Arc::new(LoadedWaveform {
            start_time_ps: 0,
            end_time_ps: 20_000,
            clock_period_ps: Some(10_000),
            clock_rising_edges_ps: Vec::new(),
            groups: vec![WaveGroup {
                id: "ports".to_owned(),
                label: "Ports".to_owned(),
                default_expanded: true,
                signals: vec![mode_sig],
                subgroups: Vec::new(),
            }],
            trigger_marker: None,
            overflow_gaps: Vec::new(),
        });
        let mut vp_enum = WaveformViewport {
            target_module: Some("fsm_two".to_owned()),
            waveform_index: Arc::new(wf_index),
            ..Default::default()
        };
        vp_enum.sync_for_waveform(&enum_wave, None);
        assert!(
            vp_enum
                .enum_table_for(&enum_wave.groups[0].signals[0])
                .is_some()
        );
        vp_enum.pin_signal("ports/mode/[0]");
        let enum_rows = flatten_visible_rows_cached(&enum_wave, &vp_enum, &mut cache);
        let pinned_bit_row = enum_rows
            .iter()
            .find(|r| {
                matches!(
                    r,
                    VisibleRow::Signal {
                        signal,
                        pinned_index: Some(0),
                        ..
                    } if signal.id == "ports/mode/[0]"
                )
            })
            .expect("pinned 1-bit slice row");
        match pinned_bit_row {
            VisibleRow::Signal {
                radix,
                enum_table,
                is_bit_slice,
                ..
            } => {
                assert!(*is_bit_slice);
                assert_eq!(*radix, ValueRadix::Binary);
                assert!(enum_table.is_none());
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn flatten_visible_rows_keeps_collapsed_lazy_signals_unloaded_with_hide_static() {
        use alchitry_waveform::{
            Layout, PortShape, ScopeStyle, WaveformLoadOptions, load_waveform,
        };

        let vcd = r#"$timescale 1ns $end
$scope module TOP $end
$scope module top $end
$var wire 1 ! clk $end
$var wire 8 " led $end
$var wire 8 # hidden_internal $end
$scope module sub_a $end
$var wire 8 $ alpha $end
$upscope $end
$scope module sub_b $end
$var wire 8 % beta $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
b00000000 "
b00000001 #
b00010000 $
b00100000 %
#5
1!
b00000001 "
#10
0!
b00000010 "
b00010001 $
"#;
        let dir = std::env::temp_dir().join(format!(
            "alchitry-gui-lazy-hide-static-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("lazy_hide_static.vcd");
        std::fs::write(&path, vcd).unwrap();

        let ports = vec![
            PortShape {
                lucid_name: "clk".to_owned(),
                sv_name: "clk".to_owned(),
                direction: "input".to_owned(),
                signed: false,
                bits: 1,
                layout: Layout::Bits,
            },
            PortShape {
                lucid_name: "led".to_owned(),
                sv_name: "led".to_owned(),
                direction: "output".to_owned(),
                signed: false,
                bits: 8,
                layout: Layout::Bits,
            },
        ];
        let wave = load_waveform(
            &path,
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("top"),
                ports: &ports,
                name_map: None,
                sim_time_ps_hint: 0,
            },
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let mut vp = WaveformViewport::default();
        vp.sync_for_waveform(&wave, None);
        vp.scope_filter = SignalScopeFilter::All;
        vp.hide_static = true;

        // With `internal` and `submodules` collapsed, flattening rows must NOT decode
        // any lazy signal even when `hide_static = true`.
        let rows = flatten_visible_rows(&wave, &vp);
        assert!(!rows.is_empty());

        let internal_sig = &wave
            .groups
            .iter()
            .find(|g| g.id == "internal")
            .unwrap()
            .signals[0];
        let subs_group = wave.groups.iter().find(|g| g.id == "submodules").unwrap();
        let alpha = &subs_group.subgroups[0].signals[0];
        let beta = &subs_group.subgroups[1].signals[0];

        assert!(!internal_sig.transitions.is_loaded());
        assert_eq!(internal_sig.transitions.memory_bytes(), 0);
        assert!(!alpha.transitions.is_loaded());
        assert!(!beta.transitions.is_loaded());

        // Expanding `submodules` (leaving `sub_a` and `sub_b` collapsed) still must NOT
        // decode `alpha` or `beta`.
        vp.expanded_groups.insert("submodules".to_owned());
        let _ = flatten_visible_rows(&wave, &vp);
        assert!(!alpha.transitions.is_loaded());
        assert!(!beta.transitions.is_loaded());

        // Expanding `sub_a` exposes `alpha` in visible rows WITHOUT synchronously blocking
        // the UI thread on wellen decode (`alpha` shows a loading placeholder until preloaded).
        vp.expanded_groups
            .insert(subs_group.subgroups[0].id.clone());
        // Even if `alpha` is already in `expanded_signals` (e.g. restored layout) or a bit child
        // `alpha/[0]` is queried via `find_signal_with_kind` (with `bit_cache = None`, as used by
        // value search), neither path may synchronously decode `alpha` on the UI thread.
        vp.expanded_signals.insert(alpha.id.clone());
        let bit0_id = format!("{}/[0]", alpha.id);
        let (bit0_sig, is_bit_slice) =
            find_signal_with_kind(&wave, &bit0_id).expect("lazy bit child lookup");
        assert!(is_bit_slice);
        assert!(!bit0_sig.is_loaded());
        assert!(!alpha.transitions.is_loaded());

        let rows_with_sub_a = flatten_visible_rows(&wave, &vp);
        assert!(rows_with_sub_a.iter().any(|r| matches!(
            r,
            VisibleRow::Signal { signal, .. } if signal.id == alpha.id
        )));
        assert!(!alpha.transitions.is_loaded());
        assert!(!beta.transitions.is_loaded());
        assert!(!internal_sig.transitions.is_loaded());

        // Background preloading only the visible `alpha` track decodes `alpha` while keeping
        // collapsed `beta` and `internal_sig` unloaded; `alpha` toggles so it stays visible
        // under `hide_static = true` and its expanded bit rows now appear cleanly.
        let loaded = alchitry_waveform::WaveTransitions::preload_many(std::slice::from_ref(
            &alpha.transitions,
        ));
        assert_eq!(loaded, 1);
        assert!(alpha.transitions.is_loaded());
        assert!(!beta.transitions.is_loaded());
        assert!(!internal_sig.transitions.is_loaded());
        let rows_after_alpha_load = flatten_visible_rows(&wave, &vp);
        assert!(rows_after_alpha_load.iter().any(|r| matches!(
            r,
            VisibleRow::Signal { signal, .. } if signal.id == alpha.id
        )));
        assert!(rows_after_alpha_load.iter().any(|r| matches!(
            r,
            VisibleRow::Signal { signal, is_bit_slice: true, .. } if signal.id == bit0_id
        )));

        // Expanding and preloading constant `internal_sig` then hides it under `hide_static = true`.
        vp.expanded_groups.insert("internal".to_owned());
        let _ = alchitry_waveform::WaveTransitions::preload_many(std::slice::from_ref(
            &internal_sig.transitions,
        ));
        assert!(internal_sig.transitions.is_loaded());
        let rows_after_internal_load = flatten_visible_rows(&wave, &vp);
        assert!(!rows_after_internal_load.iter().any(|r| matches!(
            r,
            VisibleRow::Signal { signal, .. } if signal.id == internal_sig.id
        )));
    }
}
