mod monomorphize;
mod names;
mod translate;
pub mod width;

use alchitry_diagnostics::Diagnostic;
use serde::{Deserialize, Serialize};

pub use lucid_calyx::{Bottleneck, BottleneckKind, ScheduleKind, ScheduleReport, TargetFamily};
pub use monomorphize::{ExternalLucidInstance, ExternalSvCall, external_sv_instantiations};
pub use translate::{translate, translate_with};

pub fn sv_signal_name(lucid: &str) -> String {
    names::legal_name(lucid.to_owned())
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TranslateOptions {
    pub simulation: bool,
    /// Concrete Lucid module instantiations discovered inside SystemVerilog
    /// sources or testbenches so monomorphized modules generate matching
    /// specializations and dispatch wrappers without modifying SV code.
    pub external_instances: Vec<ExternalLucidInstance>,
    /// Target FPGA family for HLS primitive selection and timing-driven
    /// scheduling (Artix-7 DSP multipliers vs. iCE40 shift-add multipliers).
    pub target_family: TargetFamily,
    /// Optional project clock period in nanoseconds (from `.acf` clock constraints).
    pub clock_period_ns: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvFile {
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalName {
    pub lucid_name: String,
    pub sv_name: String,
    pub kind: String,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleName {
    pub lucid_module: String,
    pub lucid_file: String,
    pub sv_module: String,
    pub sv_file: String,
    pub signals: Vec<SignalName>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameMap {
    pub modules: Vec<ModuleName>,
}

#[derive(Clone, Debug, Default)]
pub struct Translation {
    pub files: Vec<SvFile>,
    pub name_map: NameMap,
    pub diagnostics: Vec<Diagnostic>,
    /// Phase-2 HLS scheduling reports for compiled `hls pipeline`s,
    /// `pipeline for` loops, and timing-cut modules.
    pub hls_reports: Vec<ScheduleReport>,
}

impl Translation {
    pub fn name_map_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.name_map)
    }
}

pub(crate) use names::signal_name;
