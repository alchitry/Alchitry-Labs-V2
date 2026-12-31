pub mod debug_instrument;
mod monomorphize;
mod names;
mod translate;
pub mod width;

use std::collections::BTreeMap;

use alchitry_diagnostics::Diagnostic;
use serde::{Deserialize, Serialize};

pub use debug_instrument::{
    DebugInstrumentSpec, InstrumentProfile, InstrumentTransport, InstrumentedResult, TappedSignal,
    generate_vivado_debugger_xdc, instrument_translation,
};
pub use lucid_calyx::{Bottleneck, BottleneckKind, ScheduleKind, ScheduleReport, TargetFamily};
pub use monomorphize::{ExternalLucidInstance, ExternalSvCall, external_sv_instantiations};
pub use translate::{
    SynthesizedSvStubs, synthesize_sv_stubs, translate, translate_file_detached,
    translate_file_preview, translate_with,
};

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
    /// Concretely elaborated interfaces for external SystemVerilog modules
    /// instantiated with parameter overrides, keyed by
    /// `(module_name, sorted (param_name, sv_literal))`.
    pub external_sv_overrides:
        BTreeMap<(String, Vec<(String, String)>), lucid_analysis::ModuleInterface>,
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
    /// Packed bit/array dimensions from outermost to innermost (e.g. `led[8]` -> `[8]`,
    /// `arr[4][8]` -> `[4, 8]`, scalar -> `[1]`), derived directly from `lucid_analysis::Width`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dims: Vec<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub signed: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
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
    /// Single-endpoint false path (e.g. SV `(* alchitry_false_path *)` directly on a port, register, or instance).
    FalsePathEndpoint {
        endpoint: TimingEndpoint,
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
    /// Native SystemVerilog / Verilog modules (and generated Lucid dispatch wrappers)
    /// indexed for timing source mapping and CDC constraint propagation while keeping
    /// `modules` strictly Lucid/HLS-only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sv_modules: Vec<ModuleName>,
}

impl NameMap {
    /// Iterates over all translated Lucid/HLS modules followed by native SystemVerilog modules.
    pub fn all_modules(&self) -> impl Iterator<Item = &ModuleName> {
        self.modules.iter().chain(self.sv_modules.iter())
    }

    /// Infers the bit width of a Lucid signal path (supporting multi-hop child instances,
    /// DFF base shorthand, array indexing, and explicit constant bit-slices such as
    /// `wide[7:0]` or `bus[0 +: 4]`) directly from semantic `SignalName.dims` and
    /// `ModuleName.instances` without parsing generated SystemVerilog text.
    pub fn infer_signal_width(&self, sv_module: &str, lucid_path: &str) -> Option<u32> {
        let mut curr_mod = sv_module;
        let mut rem = lucid_path.trim();

        for _ in 0..32 {
            let Some((inst_cand, rest)) = rem.split_once('.') else {
                break;
            };
            if inst_cand.contains('[') {
                break;
            }
            let module = self.all_modules().find(|m| m.sv_module == curr_mod)?;
            let Some(child) = module
                .instances
                .iter()
                .find(|i| i.lucid_name == inst_cand || i.sv_name == inst_cand)
            else {
                break;
            };
            if self.all_modules().any(|m| m.sv_module == child.sv_module) {
                curr_mod = child.sv_module.as_str();
                rem = rest;
            } else {
                break;
            }
        }

        // Split optional trailing `[...]` selectors from the base signal identifier
        let mut selectors = Vec::new();
        let base = if let Some(first_bracket) = rem.find('[') {
            let mut s = &rem[first_bracket..];
            while let Some(open) = s.find('[') {
                let close = s[open + 1..].find(']')? + open + 1;
                selectors.push(s[open + 1..close].trim());
                s = &s[close + 1..];
            }
            rem[..first_bracket].trim()
        } else {
            rem
        };

        // Explicit constant slice selector (`[7:0]`, `[0 +: 4]`, `[7 -: 4]`)
        if let Some(&last_sel) = selectors.last() {
            if let Some((_, len_s)) = last_sel
                .split_once("+:")
                .or_else(|| last_sel.split_once("-:"))
            {
                if let Ok(w) = len_s.trim().replace('_', "").parse::<u32>()
                    && w > 0
                {
                    return Some(w);
                }
            } else if let Some((msb_s, lsb_s)) = last_sel.split_once(':')
                && let (Ok(msb), Ok(lsb)) = (
                    msb_s.trim().replace('_', "").parse::<i64>(),
                    lsb_s.trim().replace('_', "").parse::<i64>(),
                )
            {
                return Some((msb - lsb).unsigned_abs() as u32 + 1);
            }
        }

        let module = self.all_modules().find(|m| m.sv_module == curr_mod)?;
        let with_q = format!("{base}.q");
        let signal = module
            .signals
            .iter()
            .find(|s| s.lucid_name == base)
            .or_else(|| module.signals.iter().find(|s| s.lucid_name == with_q))?;
        if signal.dims.is_empty() {
            return None;
        }
        if selectors.len() >= signal.dims.len() {
            return Some(1);
        }
        let width: u32 = signal.dims[selectors.len()..].iter().copied().product();
        Some(width.max(1))
    }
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
