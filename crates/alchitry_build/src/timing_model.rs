use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::UtilizationSummary;

pub const TIMING_REPORT_FILE: &str = "timing_report.json";
pub const TIMING_HISTORY_FILE: &str = "timing_history.json";
pub const VIVADO_TIMING_META_FILE: &str = "alchitry_timing_meta.json";
const MAX_TIMING_HISTORY_ENTRIES: usize = 25;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingStatus {
    Met,
    /// Timing constraints were met only after a recovery pass such as Vivado
    /// post-route `phys_opt_design`.
    MetWithWarning,
    Failed,
    #[default]
    Unknown,
}

impl TimingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Met => "met",
            Self::MetWithWarning => "met_with_warning",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Met => "Met",
            Self::MetWithWarning => "Marginal",
            Self::Failed => "Failed",
            Self::Unknown => "Unknown",
        }
    }

    pub fn is_met(self) -> bool {
        matches!(self, Self::Met | Self::MetWithWarning)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingToolchain {
    Vivado,
    NextpnrXilinx,
    NextpnrIce40,
    IceCube2,
    #[default]
    Unknown,
}

impl TimingToolchain {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vivado => "Vivado",
            Self::NextpnrXilinx => "nextpnr-xilinx",
            Self::NextpnrIce40 => "nextpnr-ice40",
            Self::IceCube2 => "iCEcube2",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingReportStage {
    PostRoute,
    PostSynthesis,
    #[default]
    Unknown,
}

impl TimingReportStage {
    pub fn label(self) -> &'static str {
        match self {
            Self::PostRoute => "Post-Route",
            Self::PostSynthesis => "Post-Synthesis",
            Self::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingCheckType {
    #[default]
    Setup,
    Hold,
    PulseWidth,
    Recovery,
    Removal,
}

impl TimingCheckType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Setup => "Setup",
            Self::Hold => "Hold",
            Self::PulseWidth => "Pulse Width",
            Self::Recovery => "Recovery",
            Self::Removal => "Removal",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingCheckMetrics {
    pub worst_slack_ns: Option<f64>,
    pub total_negative_slack_ns: Option<f64>,
    pub failing_endpoints: Option<u32>,
    pub total_endpoints: Option<u32>,
}

impl TimingCheckMetrics {
    pub fn has_failure(&self) -> bool {
        self.worst_slack_ns.is_some_and(|v| v < 0.0)
            || self.total_negative_slack_ns.is_some_and(|v| v < 0.0)
            || self.failing_endpoints.is_some_and(|c| c > 0)
    }

    pub fn is_empty(&self) -> bool {
        self.worst_slack_ns.is_none()
            && self.total_negative_slack_ns.is_none()
            && self.failing_endpoints.is_none()
            && self.total_endpoints.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PostRoutePhysOptOutcome {
    pub ran: bool,
    pub pre_wns_ns: Option<f64>,
    pub pre_whs_ns: Option<f64>,
    pub post_wns_ns: Option<f64>,
    pub post_whs_ns: Option<f64>,
    pub closed_timing: bool,
}

impl PostRoutePhysOptOutcome {
    pub fn marginal_warning_message(&self) -> Option<String> {
        if !self.ran || !self.closed_timing {
            return None;
        }
        let detail = match (self.pre_wns_ns, self.post_wns_ns) {
            (Some(pre), Some(post)) if pre < 0.0 => {
                format!(" (WNS {pre:+.3} ns → {post:+.3} ns)")
            }
            _ => match (self.pre_whs_ns, self.post_whs_ns) {
                (Some(pre), Some(post)) if pre < 0.0 => {
                    format!(" (WHS {pre:+.3} ns → {post:+.3} ns)")
                }
                _ => String::new(),
            },
        };
        Some(format!(
            "Timing passed only after post-route physical optimization{detail}. Your design has marginal timing and small changes may fail timing."
        ))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MappedTimingEndpoint {
    /// Human-readable Lucid hierarchical path (e.g. `dp.acc`).
    pub display: String,
    /// Original Lucid module name (unmangled from monomorphization suffixes).
    pub module: String,
    /// Matched Lucid signal / `var` / DFF name, when identified.
    pub signal: Option<String>,
    /// Lucid source file path from `NameMap`, when available.
    pub file: Option<String>,
    /// Start byte offset of the matched declaration in `file`, when known.
    pub byte_start: Option<u32>,
    /// End byte offset of the matched declaration in `file`, when known.
    pub byte_end: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingPathSummary {
    pub slack_ns: Option<f64>,
    pub source: Option<String>,
    pub destination: Option<String>,
    pub data_path_delay_ns: Option<f64>,
    pub logic_levels: Option<u32>,
    pub lucid_source: Option<MappedTimingEndpoint>,
    pub lucid_destination: Option<MappedTimingEndpoint>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockTiming {
    pub name: String,
    pub period_ns: Option<f64>,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub whs_ns: Option<f64>,
    pub ths_ns: Option<f64>,
    pub failing_endpoints: Option<u32>,
    pub total_endpoints: Option<u32>,
    pub achieved_mhz: Option<f64>,
    pub constraints_met: bool,
}

impl ClockTiming {
    pub fn estimated_fmax_mhz(&self) -> Option<f64> {
        if let Some(achieved) = self.achieved_mhz.filter(|f| f.is_finite() && *f > 0.0) {
            return Some(achieved);
        }
        estimate_fmax_mhz(self.period_ns?, self.wns_ns?)
    }

    pub fn target_mhz(&self) -> Option<f64> {
        self.period_ns
            .filter(|p| p.is_finite() && *p > 0.0)
            .map(|p| 1000.0 / p)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClockInteraction {
    pub from_clock: String,
    pub to_clock: String,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub failing_endpoints: Option<u32>,
    pub total_endpoints: Option<u32>,
    pub path_requirement_ns: Option<f64>,
    pub inter_clock_constraints: String,
    pub unsafe_cdc: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingCheckWarning {
    pub kind: String,
    pub count: u32,
    pub severity: String,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedEndpointConfidence {
    Exact,
    ModuleOnly,
    IpCore,
    #[default]
    Unresolved,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResolvedLucidLocation {
    pub display: String,
    pub module: Option<String>,
    pub instance_path: Vec<String>,
    pub signal: Option<String>,
    pub bit_index: Option<String>,
    pub file: Option<String>,
    pub start: Option<u32>,
    pub end: Option<u32>,
    pub confidence: ResolvedEndpointConfidence,
}

impl ResolvedLucidLocation {
    /// Returns `true` when resolution identified a specific Lucid signal rather than
    /// falling back to only a module/instance name or opaque IP core.
    pub fn has_meaningful_name(&self) -> bool {
        self.confidence == ResolvedEndpointConfidence::Exact && !self.display.is_empty()
    }

    pub fn to_mapped_endpoint(&self) -> MappedTimingEndpoint {
        MappedTimingEndpoint {
            display: self.display.clone(),
            module: self.module.clone().unwrap_or_default(),
            signal: self.signal.clone(),
            file: self.file.clone(),
            byte_start: self.start,
            byte_end: self.end,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingHopKind {
    Logic,
    Route,
    Clock,
    #[default]
    Unknown,
}

impl TimingHopKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Logic => "Logic",
            Self::Route => "Route",
            Self::Clock => "Clock",
            Self::Unknown => "Other",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingHop {
    pub kind: TimingHopKind,
    pub cell_type: Option<String>,
    pub resource: String,
    pub location: Option<String>,
    pub fanout: Option<u32>,
    pub incr_delay_ns: Option<f64>,
    pub cumulative_ns: Option<f64>,
    pub lucid: Option<ResolvedLucidLocation>,
}

impl TimingHop {
    pub fn raw_label(&self) -> &str {
        if !self.resource.is_empty() {
            self.resource.as_str()
        } else {
            self.cell_type.as_deref().unwrap_or("—")
        }
    }

    pub fn translated_name(&self) -> Option<&str> {
        self.lucid
            .as_ref()
            .filter(|loc| loc.has_meaningful_name())
            .map(|loc| loc.display.as_str())
    }

    pub fn display_name(&self) -> &str {
        self.translated_name().unwrap_or_else(|| self.raw_label())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingDiagnosisKind {
    LogicBound,
    WideArithmetic,
    RoutingBound,
    HighFanout,
    CrossClockDomain,
    HoldViolation,
    PulseWidthViolation,
    UnregisteredBram,
    UnconstrainedPaths,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimingDiagnosis {
    pub kind: TimingDiagnosisKind,
    pub badge: String,
    pub message: String,
    pub suggestion: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingPath {
    pub index: usize,
    pub check_type: TimingCheckType,
    pub slack_ns: Option<f64>,
    pub requirement_ns: Option<f64>,
    pub launch_clock: Option<String>,
    pub capture_clock: Option<String>,
    pub clock_skew_ns: Option<f64>,
    pub clock_uncertainty_ns: Option<f64>,
    pub data_path_delay_ns: Option<f64>,
    pub logic_delay_ns: Option<f64>,
    pub route_delay_ns: Option<f64>,
    pub logic_levels: Option<u32>,
    pub max_fanout: Option<u32>,
    pub source: String,
    pub destination: String,
    pub source_lucid: Option<ResolvedLucidLocation>,
    pub destination_lucid: Option<ResolvedLucidLocation>,
    pub hops: Vec<TimingHop>,
    pub diagnoses: Vec<TimingDiagnosis>,
}

impl TimingPath {
    pub fn is_failing(&self) -> bool {
        self.slack_ns.is_some_and(|s| s < 0.0)
    }

    pub fn translated_source(&self) -> Option<&str> {
        self.source_lucid
            .as_ref()
            .filter(|loc| loc.has_meaningful_name())
            .map(|loc| loc.display.as_str())
    }

    pub fn translated_destination(&self) -> Option<&str> {
        self.destination_lucid
            .as_ref()
            .filter(|loc| loc.has_meaningful_name())
            .map(|loc| loc.display.as_str())
    }

    pub fn display_source(&self) -> &str {
        self.translated_source().unwrap_or(self.source.as_str())
    }

    pub fn display_destination(&self) -> &str {
        self.translated_destination()
            .unwrap_or(self.destination.as_str())
    }

    pub fn logic_percent(&self) -> Option<f64> {
        let total = self.data_path_delay_ns.filter(|d| *d > 0.0)?;
        let logic = self.logic_delay_ns?;
        Some((logic / total * 100.0).clamp(0.0, 100.0))
    }

    pub fn route_percent(&self) -> Option<f64> {
        let total = self.data_path_delay_ns.filter(|d| *d > 0.0)?;
        let route = self.route_delay_ns?;
        Some((route / total * 100.0).clamp(0.0, 100.0))
    }

    pub fn to_path_summary(&self) -> TimingPathSummary {
        TimingPathSummary {
            slack_ns: self.slack_ns,
            source: (!self.source.is_empty()).then(|| self.source.clone()),
            destination: (!self.destination.is_empty()).then(|| self.destination.clone()),
            data_path_delay_ns: self.data_path_delay_ns,
            logic_levels: self.logic_levels,
            lucid_source: self
                .source_lucid
                .as_ref()
                .filter(|loc| loc.has_meaningful_name())
                .map(ResolvedLucidLocation::to_mapped_endpoint),
            lucid_destination: self
                .destination_lucid
                .as_ref()
                .filter(|loc| loc.has_meaningful_name())
                .map(ResolvedLucidLocation::to_mapped_endpoint),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModuleTimingHotspot {
    pub instance_path: String,
    pub module_name: String,
    pub file: Option<String>,
    pub failing_paths: u32,
    pub total_paths: u32,
    pub worst_slack_ns: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingSummary {
    pub status: TimingStatus,
    pub constraints_met: bool,
    pub toolchain: TimingToolchain,
    pub report_stage: TimingReportStage,
    pub post_route_phys_opt: Option<PostRoutePhysOptOutcome>,
    pub marginal_warning: Option<String>,

    pub setup: Option<TimingCheckMetrics>,
    pub hold: Option<TimingCheckMetrics>,
    pub pulse_width: Option<TimingCheckMetrics>,

    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub period_ns: Option<f64>,
    pub fmax_mhz: Option<f64>,
    pub failing_endpoints: Option<u32>,
    pub worst_path: Option<TimingPathSummary>,
    pub clocks: Vec<ClockTiming>,

    pub clock_interactions: Vec<ClockInteraction>,
    pub check_warnings: Vec<TimingCheckWarning>,
    pub paths: Vec<TimingPath>,
    pub module_hotspots: Vec<ModuleTimingHotspot>,
    pub raw_report_paths: Vec<PathBuf>,
    pub checkpoint_path: Option<PathBuf>,
}

impl TimingSummary {
    pub fn estimated_fmax_mhz(&self) -> Option<f64> {
        if let Some(fmax) = self.fmax_mhz.filter(|f| f.is_finite() && *f > 0.0) {
            return Some(fmax);
        }
        if let Some(clock) = self
            .clocks
            .iter()
            .filter(|clock| clock.estimated_fmax_mhz().is_some())
            .min_by(|a, b| match (a.wns_ns, b.wns_ns) {
                (Some(aw), Some(bw)) => aw.total_cmp(&bw),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a
                    .estimated_fmax_mhz()
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.estimated_fmax_mhz().unwrap_or(f64::INFINITY)),
            })
            && let Some(fmax) = clock.estimated_fmax_mhz()
        {
            return Some(fmax);
        }
        estimate_fmax_mhz(self.period_ns?, self.wns_ns?)
    }

    /// Returns `true` when more than one clock domain was reported, making a
    /// single aggregate Fmax figure ambiguous.
    pub fn has_multiple_clocks(&self) -> bool {
        self.clocks.len() > 1
    }

    pub fn is_marginal(&self) -> bool {
        self.status == TimingStatus::MetWithWarning || self.marginal_warning.is_some()
    }

    pub fn has_timing_violation(&self) -> bool {
        self.wns_ns.is_some_and(|v| v < 0.0)
            || self.tns_ns.is_some_and(|v| v < 0.0)
            || self
                .setup
                .as_ref()
                .is_some_and(TimingCheckMetrics::has_failure)
            || self
                .hold
                .as_ref()
                .is_some_and(TimingCheckMetrics::has_failure)
            || self
                .pulse_width
                .as_ref()
                .is_some_and(TimingCheckMetrics::has_failure)
            || self.failing_endpoints.is_some_and(|c| c > 0)
            || self.clocks.iter().any(|c| !c.constraints_met)
            || self.paths.iter().any(TimingPath::is_failing)
    }

    pub fn is_failed(&self) -> bool {
        self.status == TimingStatus::Failed || self.has_timing_violation()
    }

    pub fn whs_ns(&self) -> Option<f64> {
        self.hold.as_ref().and_then(|h| h.worst_slack_ns)
    }

    pub fn ths_ns(&self) -> Option<f64> {
        self.hold.as_ref().and_then(|h| h.total_negative_slack_ns)
    }

    pub fn wpws_ns(&self) -> Option<f64> {
        self.pulse_width.as_ref().and_then(|p| p.worst_slack_ns)
    }

    pub fn total_failing_endpoints(&self) -> u32 {
        let mut total = 0u32;
        let mut any = false;
        for metrics in [&self.setup, &self.hold, &self.pulse_width]
            .into_iter()
            .flatten()
        {
            if let Some(failing) = metrics.failing_endpoints {
                total = total.saturating_add(failing);
                any = true;
            }
        }
        if any {
            total
        } else {
            self.failing_endpoints.unwrap_or(0)
        }
    }

    /// Synchronizes `status`, `marginal_warning`, `worst_path`, and `fmax_mhz`
    /// from the detailed fields so consumers always see consistent data.
    pub fn finalize(&mut self) {
        if let Some(outcome) = &self.post_route_phys_opt
            && outcome.ran
            && outcome.closed_timing
            && self.constraints_met
        {
            self.status = TimingStatus::MetWithWarning;
            if self.marginal_warning.is_none() {
                self.marginal_warning = outcome.marginal_warning_message();
            }
        } else if self.constraints_met {
            if self.status == TimingStatus::Unknown {
                self.status = TimingStatus::Met;
            }
        } else if self.status == TimingStatus::Failed || self.has_timing_violation() {
            self.status = TimingStatus::Failed;
        } else {
            self.status = TimingStatus::Unknown;
        }

        if self.worst_path.is_none()
            && let Some(first) = self.paths.first()
        {
            self.worst_path = Some(first.to_path_summary());
        }
        if self.fmax_mhz.is_none() {
            self.fmax_mhz = self.estimated_fmax_mhz();
        }
    }

    pub fn write_to_build_dir(&self, build_dir: &Path) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(build_dir.join(TIMING_REPORT_FILE), json);
        }
    }

    pub fn read_from_build_dir(build_dir: &Path) -> Option<Self> {
        let text = fs::read_to_string(build_dir.join(TIMING_REPORT_FILE)).ok()?;
        serde_json::from_str(&text).ok()
    }
}

pub(crate) fn estimate_fmax_mhz(period_ns: f64, wns_ns: f64) -> Option<f64> {
    if !period_ns.is_finite() || !wns_ns.is_finite() || period_ns <= 0.0 {
        return None;
    }
    let achieved_period_ns = period_ns - wns_ns;
    (achieved_period_ns > 0.0).then_some(1000.0 / achieved_period_ns)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimingHistoryEntry {
    pub timestamp_secs: u64,
    pub board: String,
    pub toolchain: TimingToolchain,
    pub strategy: String,
    pub status: TimingStatus,
    pub constraints_met: bool,
    pub wns_ns: Option<f64>,
    pub tns_ns: Option<f64>,
    pub whs_ns: Option<f64>,
    pub fmax_mhz: Option<f64>,
    pub failing_endpoints: Option<u32>,
    pub worst_module: Option<String>,
    pub post_route_phys_opt_used: bool,
    pub lut_percent: Option<f64>,
    pub ff_percent: Option<f64>,
}

pub fn read_timing_history(build_dir: impl AsRef<Path>) -> Vec<TimingHistoryEntry> {
    let path = build_dir.as_ref().join(TIMING_HISTORY_FILE);
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn record_timing_history(
    build_dir: impl AsRef<Path>,
    board: &str,
    strategy: &str,
    timing: &TimingSummary,
    utilization: Option<&UtilizationSummary>,
) -> Vec<TimingHistoryEntry> {
    let build_dir = build_dir.as_ref();
    let mut history = read_timing_history(build_dir);
    let timestamp_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let worst_module = timing
        .module_hotspots
        .first()
        .map(|h| h.instance_path.clone())
        .or_else(|| {
            timing
                .paths
                .first()
                .and_then(|p| p.destination_lucid.as_ref())
                .and_then(|loc| loc.module.clone())
        });
    let find_util = |names: &[&str]| {
        utilization.and_then(|u| {
            u.resources
                .iter()
                .find(|r| names.iter().any(|n| r.name.eq_ignore_ascii_case(n)))
                .and_then(|r| r.percent())
        })
    };
    let entry = TimingHistoryEntry {
        timestamp_secs,
        board: board.to_owned(),
        toolchain: timing.toolchain,
        strategy: strategy.to_owned(),
        status: timing.status,
        constraints_met: timing.constraints_met,
        wns_ns: timing.wns_ns,
        tns_ns: timing.tns_ns,
        whs_ns: timing.whs_ns(),
        fmax_mhz: timing.estimated_fmax_mhz(),
        failing_endpoints: Some(timing.total_failing_endpoints()),
        worst_module,
        post_route_phys_opt_used: timing.post_route_phys_opt.as_ref().is_some_and(|p| p.ran),
        lut_percent: find_util(&["LUT", "LC", "Slice LUTs"]),
        ff_percent: find_util(&["FF", "Slice Registers"]),
    };
    history.push(entry);
    if history.len() > MAX_TIMING_HISTORY_ENTRIES {
        let excess = history.len() - MAX_TIMING_HISTORY_ENTRIES;
        history.drain(0..excess);
    }
    if let Ok(json) = serde_json::to_string_pretty(&history) {
        let _ = fs::write(build_dir.join(TIMING_HISTORY_FILE), json);
    }
    history
}
