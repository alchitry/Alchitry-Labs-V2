pub mod debug_instrument;
mod monomorphize;
mod names;
mod translate;
pub mod width;

use alchitry_diagnostics::Diagnostic;
use serde::{Deserialize, Serialize};

pub use debug_instrument::{
    DebugInstrumentSpec, InstrumentProfile, InstrumentTransport, InstrumentedResult, TappedSignal,
    generate_vivado_debugger_xdc, instrument_translation,
};
pub use lucid_calyx::{Bottleneck, BottleneckKind, ScheduleKind, ScheduleReport, TargetFamily};
pub use monomorphize::{ExternalLucidInstance, ExternalSvCall, external_sv_instantiations};
pub use translate::{translate, translate_file_detached, translate_file_preview, translate_with};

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

/// Parameter metadata for a Lucid module whose parameters inline during
/// monomorphization in detached SystemVerilog preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewParam {
    pub name: String,
    /// Source text of the parameter's default (`= expr`) or test (`~ expr`) value, if declared.
    pub default_expr: Option<String>,
    /// True when the parameter uses a test-only value (`~ expr`) rather than a default (`= expr`).
    pub test_only: bool,
    /// Optional parameter constraint expression text (for example `WIDTH > 0`).
    pub constraint: Option<String>,
}

/// Detached preview translation result for a single Lucid module (or `lucid_globals`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewModule {
    pub lucid_name: String,
    pub sv_name: String,
    pub sv_file_name: String,
    pub text: String,
    /// True when this module was monomorphized (its parameters inline into the generated SV).
    pub monomorphized: bool,
    /// Parameters that inline from monomorphization (empty for generic/parameterless modules).
    pub inlined_params: Vec<PreviewParam>,
    /// Parse, evaluation, missing-value, or constraint errors for this module's preview parameters.
    pub param_errors: Vec<String>,
}

/// Result of detached SystemVerilog preview translation for a single Lucid file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewTranslation {
    pub modules: Vec<PreviewModule>,
    pub diagnostics: Vec<Diagnostic>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvFile {
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignalShape {
    Bits { width: u32 },
    Array { len: u32, elem: Box<SignalShape> },
    Struct { fields: Vec<StructFieldShape> },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructFieldShape {
    pub name: String,
    pub shape: SignalShape,
}

impl SignalShape {
    pub fn bit_width(&self) -> Option<u32> {
        match self {
            Self::Bits { width } => Some(*width),
            Self::Array { len, elem } => elem.bit_width()?.checked_mul(*len),
            Self::Struct { fields } => fields.iter().try_fold(0u32, |total, field| {
                total.checked_add(field.shape.bit_width()?)
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalName {
    pub lucid_name: String,
    pub sv_name: String,
    pub kind: String,
    pub start: u32,
    pub end: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<SignalShape>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceName {
    pub lucid_name: String,
    pub sv_name: String,
    pub lucid_module: String,
    pub sv_module: String,
    #[serde(default)]
    pub array_dims: usize,
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimingEndpoint {
    /// Sequential register cell(s) derived from a Lucid `dff` (`D_<name>_q`).
    Register {
        sv_name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        indices: Vec<u32>,
    },
    /// A port of the module (maps to a hierarchical pin when instantiated, or top port if top).
    Port {
        sv_name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        indices: Vec<u32>,
    },
    /// All sequential cells inside a sub-instance of the module.
    Instance {
        sv_name: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        indices: Vec<u32>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModuleTimingConstraint {
    AsyncReg {
        endpoint: TimingEndpoint,
    },
    CdcMaxDelay {
        from: TimingEndpoint,
        to: TimingEndpoint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_ps: Option<u64>,
    },
    FalsePath {
        from: TimingEndpoint,
        to: TimingEndpoint,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleName {
    pub lucid_module: String,
    pub lucid_file: String,
    pub sv_module: String,
    pub sv_file: String,
    pub signals: Vec<SignalName>,
    #[serde(default)]
    pub instances: Vec<InstanceName>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timing_constraints: Vec<ModuleTimingConstraint>,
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
