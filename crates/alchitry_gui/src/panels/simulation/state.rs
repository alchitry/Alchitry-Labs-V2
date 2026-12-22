use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use alchitry_sim::{Simulator, TestReport, TestStatus};
use alchitry_waveform::{LoadedWaveform, ValueRadix, WaveGroup, WaveSignal, format_time_ps};
use regex::Regex;
use std::sync::LazyLock;

use crate::services::jobs::SimulationJobConfig;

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

/// Interactive timeline and signal display state for the waveform canvas.
#[derive(Clone, Debug)]
pub(crate) struct WaveformViewport {
    pub(crate) duration_ps: u64,
    pub(crate) view_start_ps: f64,
    pub(crate) view_end_ps: f64,
    pub(crate) cursor_ps: Option<u64>,
    pub(crate) ref_cursor_ps: Option<u64>,
    pub(crate) hover_ps: Option<u64>,
    pub(crate) selected_signal_id: Option<String>,
    pub(crate) expanded_groups: HashSet<String>,
    pub(crate) seeded_groups: HashSet<String>,
    pub(crate) expanded_signals: HashSet<String>,
    pub(crate) radix_overrides: HashMap<String, ValueRadix>,
    pub(crate) global_radix: Option<ValueRadix>,
    pub(crate) scope_filter: SignalScopeFilter,
    pub(crate) hide_static: bool,
    pub(crate) signal_filter: String,
}

impl Default for WaveformViewport {
    fn default() -> Self {
        Self {
            duration_ps: 100_000,
            view_start_ps: 0.0,
            view_end_ps: 100_000.0,
            cursor_ps: None,
            ref_cursor_ps: None,
            hover_ps: None,
            selected_signal_id: None,
            expanded_groups: HashSet::new(),
            seeded_groups: HashSet::new(),
            expanded_signals: HashSet::new(),
            radix_overrides: HashMap::new(),
            global_radix: None,
            scope_filter: SignalScopeFilter::Ports,
            hide_static: false,
            signal_filter: String::new(),
        }
    }
}

impl WaveformViewport {
    pub(crate) fn sync_for_waveform(
        &mut self,
        wave: &LoadedWaveform,
        failure_time_ps: Option<u64>,
    ) {
        self.duration_ps = wave.duration_ps.max(1);
        self.seed_group_defaults(&wave.groups);
        self.fit_to_duration();
        self.ref_cursor_ps = None;
        self.hover_ps = None;
        self.cursor_ps = failure_time_ps.filter(|&t| t > 0).or(Some(0));
    }

    fn seed_group_defaults(&mut self, groups: &[WaveGroup]) {
        for group in groups {
            if self.seeded_groups.insert(group.id.clone()) && group.default_expanded {
                self.expanded_groups.insert(group.id.clone());
            }
            self.seed_group_defaults(&group.subgroups);
        }
    }

    pub(crate) fn fit_to_duration(&mut self) {
        let dur = (self.duration_ps.max(1)) as f64;
        let pad = (dur * 0.03).max(1.0);
        self.view_start_ps = 0.0;
        self.view_end_ps = dur + pad;
    }

    pub(crate) fn visible_span_ps(&self) -> f64 {
        (self.view_end_ps - self.view_start_ps).max(1.0)
    }

    pub(crate) fn time_to_x(&self, time_ps: f64, width_px: f32) -> f32 {
        if width_px <= 0.0 {
            return 0.0;
        }
        let frac = (time_ps - self.view_start_ps) / self.visible_span_ps();
        (frac * f64::from(width_px)) as f32
    }

    pub(crate) fn x_to_time_ps(&self, x: f32, width_px: f32) -> u64 {
        if width_px <= 0.0 {
            return 0;
        }
        let frac = (f64::from(x) / f64::from(width_px)).clamp(0.0, 1.0);
        let t = self.view_start_ps + frac * self.visible_span_ps();
        t.round().clamp(0.0, self.duration_ps as f64) as u64
    }

    /// Zooms by `factor` (< 1.0 zooms in, > 1.0 zooms out) keeping `anchor_fraction` (0..=1) fixed.
    pub(crate) fn zoom_around(&mut self, anchor_fraction: f64, factor: f64) {
        let anchor_fraction = anchor_fraction.clamp(0.0, 1.0);
        let old_span = self.visible_span_ps();
        let max_span = (self.duration_ps.max(1) as f64) * 1.15;
        let min_span = 10.0_f64.min(max_span);
        let new_span = (old_span * factor).clamp(min_span, max_span);
        let anchor_time = self.view_start_ps + anchor_fraction * old_span;
        let mut start = anchor_time - anchor_fraction * new_span;
        let mut end = start + new_span;
        let max_end = (self.duration_ps.max(1) as f64) * 1.08;
        if start < 0.0 {
            end -= start;
            start = 0.0;
        }
        if end > max_end {
            let overflow = end - max_end;
            start = (start - overflow).max(0.0);
            end = max_end;
        }
        self.view_start_ps = start;
        self.view_end_ps = end.max(start + min_span);
    }

    pub(crate) fn pan_by_pixels(&mut self, dx_px: f32, width_px: f32) {
        if width_px <= 0.0 {
            return;
        }
        let span = self.visible_span_ps();
        let delta_ps = -(f64::from(dx_px) / f64::from(width_px)) * span;
        let max_end = (self.duration_ps.max(1) as f64) * 1.08;
        let mut start = self.view_start_ps + delta_ps;
        let mut end = self.view_end_ps + delta_ps;
        if start < 0.0 {
            end -= start;
            start = 0.0;
        }
        if end > max_end {
            let overflow = end - max_end;
            start = (start - overflow).max(0.0);
            end = max_end;
        }
        self.view_start_ps = start;
        self.view_end_ps = end.max(start + 1.0);
    }

    /// Moves cursor to `time_ps` and recenters the viewport if `time_ps` is outside the visible span.
    pub(crate) fn jump_to_time(&mut self, time_ps: u64) {
        let clamped = time_ps.min(self.duration_ps);
        self.cursor_ps = Some(clamped);
        let t = clamped as f64;
        if t < self.view_start_ps || t > self.view_end_ps {
            let span = self.visible_span_ps();
            let max_end = (self.duration_ps.max(1) as f64) * 1.08;
            let mut start = (t - span * 0.5).max(0.0);
            let mut end = start + span;
            if end > max_end {
                end = max_end;
                start = (end - span).max(0.0);
            }
            self.view_start_ps = start;
            self.view_end_ps = end.max(start + 1.0);
        }
    }

    pub(crate) fn effective_radix(&self, signal: &WaveSignal) -> ValueRadix {
        self.radix_overrides
            .get(&signal.id)
            .copied()
            .or(self.global_radix)
            .unwrap_or(signal.default_radix)
    }

    pub(crate) fn inspect_time_ps(&self) -> u64 {
        self.hover_ps.or(self.cursor_ps).unwrap_or(0)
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
                        if group.id == "ports" || group.id == "top" {
                            self.expanded_groups.insert(group.id.clone());
                        } else {
                            self.expanded_groups.remove(&group.id);
                        }
                    }
                }
                SignalScopeFilter::WithInternal => {
                    for group in &wave.groups {
                        if group.id == "ports" || group.id == "top" || group.id == "internal" {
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
        signal: WaveSignal,
        depth: usize,
        has_children: bool,
        expanded: bool,
        radix: ValueRadix,
    },
}

/// Flattens a `LoadedWaveform` into visible rows according to expansion, scope, static toggle, and filter text.
pub(crate) fn flatten_visible_rows(
    wave: &LoadedWaveform,
    viewport: &WaveformViewport,
) -> Vec<VisibleRow> {
    let filter = viewport.signal_filter.trim().to_ascii_lowercase();
    let filtering = !filter.is_empty();
    let mut rows = Vec::new();
    for group in &wave.groups {
        if !filtering && !group_visible_for_scope(group, viewport.scope_filter) {
            continue;
        }
        collect_group_rows(group, 0, &filter, filtering, viewport, &mut rows);
    }
    rows
}

fn group_visible_for_scope(group: &WaveGroup, scope: SignalScopeFilter) -> bool {
    match scope {
        SignalScopeFilter::Ports => group.id == "ports" || group.id == "top",
        SignalScopeFilter::WithInternal => {
            group.id == "ports" || group.id == "top" || group.id == "internal"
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
    out: &mut Vec<VisibleRow>,
) {
    let matching_count = count_matching_signals(group, filter, viewport.hide_static);
    if filtering && matching_count == 0 {
        return;
    }
    let expanded = filtering || viewport.expanded_groups.contains(&group.id);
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
        collect_signal_rows(signal, depth + 1, filter, filtering, viewport, out);
    }
    for subgroup in &group.subgroups {
        collect_group_rows(subgroup, depth + 1, filter, filtering, viewport, out);
    }
}

fn collect_signal_rows(
    signal: &WaveSignal,
    depth: usize,
    filter: &str,
    filtering: bool,
    viewport: &WaveformViewport,
    out: &mut Vec<VisibleRow>,
) {
    let self_matches = signal_matches(signal, filter, viewport.hide_static);
    let child_matches = signal
        .children
        .iter()
        .any(|child| subtree_signal_matches(child, filter, viewport.hide_static));
    if !self_matches && !child_matches {
        return;
    }
    let has_children = !signal.children.is_empty();
    let expanded = has_children
        && ((filtering && child_matches) || viewport.expanded_signals.contains(&signal.id));
    out.push(VisibleRow::Signal {
        signal: signal.clone(),
        depth,
        has_children,
        expanded,
        radix: viewport.effective_radix(signal),
    });
    if expanded {
        for child in &signal.children {
            collect_signal_rows(child, depth + 1, filter, filtering, viewport, out);
        }
    }
}

fn signal_matches(signal: &WaveSignal, filter: &str, hide_static: bool) -> bool {
    if hide_static && signal.is_static && !signal.is_clock {
        return false;
    }
    if filter.is_empty() {
        return true;
    }
    signal.name.to_ascii_lowercase().contains(filter)
        || signal.full_path.to_ascii_lowercase().contains(filter)
}

fn subtree_signal_matches(signal: &WaveSignal, filter: &str, hide_static: bool) -> bool {
    signal_matches(signal, filter, hide_static)
        || signal
            .children
            .iter()
            .any(|child| subtree_signal_matches(child, filter, hide_static))
}

fn count_matching_signals(group: &WaveGroup, filter: &str, hide_static: bool) -> usize {
    let direct = group
        .signals
        .iter()
        .filter(|sig| subtree_signal_matches(sig, filter, hide_static))
        .count();
    let nested: usize = group
        .subgroups
        .iter()
        .map(|sub| count_matching_signals(sub, filter, hide_static))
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
            lines.push(ConsoleLine {
                text: message.clone(),
                timestamp_ps: (report.sim_time_ps > 0).then_some(report.sim_time_ps),
                severity: ConsoleSeverity::Error,
                location: report.location.clone(),
            });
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
            duration_ps: 100_000,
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
}
