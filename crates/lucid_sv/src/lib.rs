mod names;
mod translate;
pub mod width;

use alchitry_diagnostics::Diagnostic;
use serde::{Deserialize, Serialize};

pub use translate::{translate, translate_with};

pub fn sv_signal_name(lucid: &str) -> String {
    names::legal_name(lucid.to_owned())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranslateOptions {
    pub simulation: bool,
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
}

impl Translation {
    pub fn name_map_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&self.name_map)
    }
}

pub(crate) use names::signal_name;
