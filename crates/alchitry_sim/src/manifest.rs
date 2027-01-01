use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use alchitry_toolchain::{Profile, Tool, Toolchain};
use alchitry_waveform::{Layout, PortShape};
use lucid_analysis::value::{BitList, StructType, Value, Width};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{SimError, stage::StagedDesign};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Simulator {
    #[default]
    Icarus,
    Verilator,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trace {
    #[default]
    Fst,
    Vcd,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainPaths {
    pub root: PathBuf,
    pub iverilog: PathBuf,
    pub vvp: PathBuf,
    pub verilator: PathBuf,
    pub python: PathBuf,
}

impl From<&Toolchain> for ToolchainPaths {
    fn from(toolchain: &Toolchain) -> Self {
        Self {
            root: toolchain.installed.root.clone(),
            iverilog: toolchain.path(Tool::Iverilog),
            vvp: toolchain.path(Tool::Vvp),
            verilator: toolchain.path(Tool::Verilator),
            python: toolchain.path(Tool::Python),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimManifest {
    pub version: u32,
    #[serde(default)]
    pub trace: Trace,
    pub sources: Vec<PathBuf>,
    pub includes: Vec<PathBuf>,
    pub defines: BTreeMap<String, String>,
    pub extra_toplevels: Vec<String>,
    pub toolchain: ToolchainPaths,
    pub name_map: PathBuf,
    pub out_dir: PathBuf,
    pub targets: Vec<SimTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimTarget {
    pub id: String,
    pub module: String,
    pub sv_module: String,
    pub simulator: Simulator,
    pub parameters: BTreeMap<String, String>,
    pub ports: Vec<PortShape>,
    pub tests: Vec<TestRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestRef {
    pub file: PathBuf,
    pub module: String,
    pub name: String,
}

pub struct ManifestBuilder {
    manifest: SimManifest,
    sources_hash: String,
    module_port_names: BTreeMap<String, BTreeMap<String, String>>,
}

impl ManifestBuilder {
    pub fn new(
        staged: &StagedDesign,
        toolchain: &Toolchain,
        out_dir: impl Into<PathBuf>,
    ) -> Result<Self, SimError> {
        if !toolchain.has(Profile::Sim) {
            return Err(SimError::MissingProfile("sim"));
        }
        let sources_hash = hash_sources(&staged.sources, &staged.includes)?;
        let module_port_names = staged
            .translation
            .name_map
            .modules
            .iter()
            .map(|module| {
                (
                    module.lucid_module.clone(),
                    module
                        .signals
                        .iter()
                        .map(|signal| (signal.lucid_name.clone(), signal.sv_name.clone()))
                        .collect(),
                )
            })
            .collect();
        let manifest = SimManifest {
            version: 1,
            trace: Trace::Fst,
            sources: staged.sources.clone(),
            includes: staged.includes.clone(),
            defines: BTreeMap::new(),
            extra_toplevels: staged.extra_toplevels.clone(),
            toolchain: ToolchainPaths::from(toolchain),
            name_map: staged.source_directory.join("name_map.json"),
            out_dir: out_dir.into(),
            targets: Vec::new(),
        };
        Ok(Self {
            manifest,
            sources_hash,
            module_port_names,
        })
    }

    pub fn with_trace(mut self, trace: Trace) -> Self {
        self.manifest.trace = trace;
        self
    }

    pub fn target(
        &mut self,
        workspace: &mut alchitry_project::Workspace,
        module: &str,
        params: &BTreeMap<String, serde_json::Value>,
        simulator: Simulator,
        tests: Vec<TestRef>,
    ) -> Result<&SimTarget, SimError> {
        let overrides = parse_target_param_overrides(params)?;
        let sim_interface = workspace
            .sim_target(module, &overrides)
            .map_err(SimError::InvalidTarget)?;
        let ports = sim_interface
            .interface
            .ports
            .iter()
            .map(|port| {
                if port.direction == lucid_analysis::Direction::InOut {
                    return Err(SimError::InvalidTarget(vec![format!(
                        "top-level inout port '{}' is not supported by Python tests",
                        port.name
                    )]));
                }
                let (layout, bits) = layout_for_width(&port.width, &sim_interface.structs)?;
                let sv_name = self
                    .module_port_names
                    .get(module)
                    .and_then(|names| names.get(&port.name))
                    .cloned()
                    .unwrap_or_else(|| port.name.clone());
                Ok(PortShape {
                    lucid_name: port.name.clone(),
                    sv_name,
                    direction: match port.direction {
                        lucid_analysis::Direction::Input => "input",
                        lucid_analysis::Direction::Output => "output",
                        lucid_analysis::Direction::InOut => "inout",
                    }
                    .to_owned(),
                    signed: port.signed,
                    bits,
                    layout,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let parameters = params
            .iter()
            .map(|(name, value)| {
                let number = value
                    .as_i64()
                    .map(i128::from)
                    .or_else(|| value.as_u64().map(i128::from))
                    .expect("parameter integers were validated");
                (name.clone(), integer_literal(number))
            })
            .collect::<BTreeMap<_, _>>();
        let id = build_id(
            &self.sources_hash,
            module,
            &parameters,
            simulator,
            self.manifest.trace,
        );
        self.manifest.targets.push(SimTarget {
            id,
            module: module.to_owned(),
            sv_module: sim_interface.sv_module,
            simulator,
            parameters,
            ports,
            tests,
        });
        Ok(self.manifest.targets.last().expect("target was pushed"))
    }

    pub fn manifest(&self) -> &SimManifest {
        &self.manifest
    }

    pub fn into_manifest(self) -> SimManifest {
        self.manifest
    }

    pub fn write(&self, path: impl AsRef<Path>) -> Result<(), SimError> {
        let json = serde_json::to_vec_pretty(&self.manifest)?;
        fs::write(path, json)?;
        Ok(())
    }
}

/// Resolves `PortShape` descriptors for a module instantiated inside an SV testbench,
/// applying any constant parameter overrides from the DUT instantiation so parameterized
/// port widths decode accurately on SV bench waveforms.
pub(crate) fn port_shapes_for_module(
    workspace: &mut alchitry_project::Workspace,
    staged: &StagedDesign,
    module: &str,
    sv_overrides: &[sv_adapter::SvParamOverride],
) -> Vec<PortShape> {
    let overrides: Vec<(String, Value)> = if sv_overrides.is_empty() {
        Vec::new()
    } else {
        let param_names = if sv_overrides
            .iter()
            .any(|ov| matches!(ov, sv_adapter::SvParamOverride::Positional(_, _)))
        {
            workspace.module_parameter_names(module)
        } else {
            Vec::new()
        };
        let mut resolved = Vec::with_capacity(sv_overrides.len());
        for ov in sv_overrides {
            match ov {
                sv_adapter::SvParamOverride::Named(name, val) => {
                    resolved.push((name.clone(), value_from_i128(*val)));
                }
                sv_adapter::SvParamOverride::Positional(slot, val) => {
                    if let Some(name) = param_names.get(*slot) {
                        resolved.push((name.clone(), value_from_i128(*val)));
                    }
                }
            }
        }
        resolved
    };

    let sim_interface = match workspace.sim_target(module, &overrides) {
        Ok(iface) => iface,
        Err(_) if !overrides.is_empty() => {
            let Ok(iface) = workspace.sim_target(module, &[]) else {
                return Vec::new();
            };
            iface
        }
        Err(_) => return Vec::new(),
    };
    let port_sv_names: BTreeMap<String, String> = staged
        .translation
        .name_map
        .all_modules()
        .find(|m| m.lucid_module == module || m.sv_module == module)
        .map(|m| {
            m.signals
                .iter()
                .map(|s| (s.lucid_name.clone(), s.sv_name.clone()))
                .collect()
        })
        .unwrap_or_default();

    let mut ports = Vec::with_capacity(sim_interface.interface.ports.len());
    for port in &sim_interface.interface.ports {
        let Ok((layout, bits)) = layout_for_width(&port.width, &sim_interface.structs) else {
            continue;
        };
        let sv_name = port_sv_names
            .get(&port.name)
            .cloned()
            .unwrap_or_else(|| port.name.clone());
        ports.push(PortShape {
            lucid_name: port.name.clone(),
            sv_name,
            direction: match port.direction {
                lucid_analysis::Direction::Input => "input",
                lucid_analysis::Direction::Output => "output",
                lucid_analysis::Direction::InOut => "inout",
            }
            .to_owned(),
            signed: port.signed,
            bits,
            layout,
        });
    }
    ports
}

fn value_from_i128(number: i128) -> Value {
    let integer = num_bigint::BigInt::from(number);
    let signed = number < 0;
    let bit_width =
        if (signed && number >= i32::MIN as i128) || (!signed && number <= u32::MAX as i128) {
            32
        } else {
            64
        };
    Value::Bits(BitList::from_bigint(&integer, bit_width, signed))
}

pub(crate) fn parse_target_param_overrides(
    params: &BTreeMap<String, serde_json::Value>,
) -> Result<Vec<(String, Value)>, SimError> {
    params
        .iter()
        .map(|(name, value)| {
            let number = value
                .as_i64()
                .map(i128::from)
                .or_else(|| value.as_u64().map(i128::from));
            let Some(number) = number else {
                return Err(SimError::InvalidTarget(vec![format!(
                    "parameter '{name}' must be an integer"
                )]));
            };
            Ok((name.clone(), value_from_i128(number)))
        })
        .collect()
}

fn layout_for_width(width: &Width, structs: &[StructType]) -> Result<(Layout, u32), SimError> {
    match width {
        Width::Bits(bits) if *bits > 0 => Ok((Layout::Bits, *bits)),
        Width::Array(len, element) => {
            let (elem, stride) = layout_for_width(element, structs)?;
            let bits = len.checked_mul(stride).ok_or_else(|| {
                SimError::InvalidManifest("port width overflows a 32-bit bit count".to_owned())
            })?;
            Ok((
                Layout::Array {
                    len: *len,
                    stride,
                    elem: Box::new(elem),
                },
                bits,
            ))
        }
        Width::Struct(id) => {
            let structure = structs
                .iter()
                .find(|structure| structure.id == *id)
                .ok_or_else(|| {
                    SimError::InvalidManifest(format!(
                        "port references missing Lucid struct type {id}"
                    ))
                })?;
            struct_layout(structure, structs)
        }
        Width::Bits(_) | Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => {
            Err(SimError::InvalidManifest(format!(
                "port width is not known after parameter evaluation: {width:?}"
            )))
        }
    }
}

fn struct_layout(
    structure: &StructType,
    structs: &[StructType],
) -> Result<(Layout, u32), SimError> {
    let members = structure
        .members
        .iter()
        .map(|member| {
            let (layout, bits) = layout_for_width(&member.width, structs)?;
            Ok((member.name.clone(), bits, member.signed, layout))
        })
        .collect::<Result<Vec<_>, SimError>>()?;
    let total = members.iter().try_fold(0u32, |sum, (_, bits, _, _)| {
        sum.checked_add(*bits)
            .ok_or_else(|| SimError::InvalidManifest("struct width overflows u32".to_owned()))
    })?;
    let mut consumed = 0u32;
    let mut layouts = Vec::with_capacity(members.len());
    for (name, bits, signed, layout) in members {
        let lsb = total - consumed - bits;
        layouts.push((name, lsb, bits, signed, layout));
        consumed += bits;
    }
    Ok((Layout::Struct { members: layouts }, total))
}

fn integer_literal(number: i128) -> String {
    let width = if (number < 0 && number >= i32::MIN as i128)
        || (number >= 0 && number <= u32::MAX as i128)
    {
        32
    } else {
        64
    };
    if number < 0 {
        format!("-{width}'sd{}", number.unsigned_abs())
    } else {
        format!("{width}'d{number}")
    }
}

fn hash_sources(sources: &[PathBuf], includes: &[PathBuf]) -> Result<String, SimError> {
    let mut hash = Sha256::new();
    for source in sources {
        let name = source.file_name().unwrap_or_default().to_string_lossy();
        hash.update(name.as_bytes());
        hash.update(fs::read(source)?);
    }
    crate::hash_include_headers(&mut hash, includes);
    let digest = hash.finalize();
    Ok(crate::digest_hex(&digest[..]))
}

fn build_id(
    sources_hash: &str,
    module: &str,
    parameters: &BTreeMap<String, String>,
    simulator: Simulator,
    trace: Trace,
) -> String {
    let mut hash = Sha256::new();
    hash.update(sources_hash.as_bytes());
    hash.update(module.as_bytes());
    hash.update(serde_json::to_vec(parameters).unwrap_or_default());
    hash.update([simulator as u8, trace as u8]);
    let digest = hash.finalize();
    crate::digest_hex(&digest[..])
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use alchitry_project::{FileRole, Workspace};
    use alchitry_toolchain::Profile;
    use lucid_analysis::value::{StructMember, StructType, Width};

    use super::{
        Layout, ManifestBuilder, Simulator, Trace, build_id, integer_literal, layout_for_width,
    };
    use crate::{SimError, stage, test_toolchain};

    #[test]
    fn packed_array_and_struct_layouts_preserve_lucid_bit_order() {
        let structure = StructType {
            id: 7,
            name: "packet".to_owned(),
            members: vec![
                StructMember {
                    name: "header".to_owned(),
                    width: Width::Bits(8),
                    signed: false,
                    scalar: None,
                },
                StructMember {
                    name: "payload".to_owned(),
                    width: Width::Array(2, Box::new(Width::Bits(4))),
                    signed: true,
                    scalar: None,
                },
            ],
        };
        let structs = [structure];

        let (array, bits) =
            layout_for_width(&Width::Array(3, Box::new(Width::Bits(8))), &structs).unwrap();
        assert_eq!(bits, 24);
        assert_eq!(
            array,
            Layout::Array {
                len: 3,
                stride: 8,
                elem: Box::new(Layout::Bits),
            }
        );

        let (structure, bits) = layout_for_width(&Width::Struct(7), &structs).unwrap();
        assert_eq!(bits, 16);
        assert_eq!(
            structure,
            Layout::Struct {
                members: vec![
                    ("header".to_owned(), 8, 8, false, Layout::Bits),
                    (
                        "payload".to_owned(),
                        0,
                        8,
                        true,
                        Layout::Array {
                            len: 2,
                            stride: 4,
                            elem: Box::new(Layout::Bits),
                        },
                    ),
                ],
            }
        );
    }

    #[test]
    fn layout_for_width_rejects_zero_unknown_missing_struct_and_overflow() {
        assert!(matches!(
            layout_for_width(&Width::Bits(0), &[]),
            Err(SimError::InvalidManifest(_))
        ));
        assert!(matches!(
            layout_for_width(&Width::UnknownBits, &[]),
            Err(SimError::InvalidManifest(_))
        ));
        assert!(matches!(
            layout_for_width(&Width::UnknownArray(Box::new(Width::Bits(4))), &[]),
            Err(SimError::InvalidManifest(_))
        ));
        assert!(matches!(
            layout_for_width(&Width::Unknown, &[]),
            Err(SimError::InvalidManifest(_))
        ));
        assert!(matches!(
            layout_for_width(&Width::Struct(99), &[]),
            Err(SimError::InvalidManifest(msg)) if msg.contains("missing Lucid struct type 99")
        ));
        assert!(matches!(
            layout_for_width(&Width::Array(u32::MAX, Box::new(Width::Bits(2))), &[]),
            Err(SimError::InvalidManifest(msg)) if msg.contains("overflows")
        ));

        let huge_struct = StructType {
            id: 1,
            name: "huge".to_owned(),
            members: vec![
                StructMember {
                    name: "a".to_owned(),
                    width: Width::Bits(u32::MAX),
                    signed: false,
                    scalar: None,
                },
                StructMember {
                    name: "b".to_owned(),
                    width: Width::Bits(1),
                    signed: false,
                    scalar: None,
                },
            ],
        };
        assert!(matches!(
            layout_for_width(&Width::Struct(1), &[huge_struct]),
            Err(SimError::InvalidManifest(msg)) if msg.contains("overflows")
        ));
    }

    #[test]
    fn integer_literal_formats_32_and_64_bit_signed_and_unsigned_boundaries() {
        assert_eq!(integer_literal(0), "32'd0");
        assert_eq!(integer_literal(42), "32'd42");
        assert_eq!(integer_literal(i128::from(u32::MAX)), "32'd4294967295");
        assert_eq!(integer_literal(i128::from(u32::MAX) + 1), "64'd4294967296");
        assert_eq!(integer_literal(-1), "-32'sd1");
        assert_eq!(integer_literal(i128::from(i32::MIN)), "-32'sd2147483648");
        assert_eq!(
            integer_literal(i128::from(i32::MIN) - 1),
            "-64'sd2147483649"
        );
    }

    #[test]
    fn build_id_is_deterministic_and_sensitive_to_every_input() {
        let p1 = BTreeMap::from([("N".to_owned(), "32'd4".to_owned())]);
        let p2 = BTreeMap::from([("N".to_owned(), "32'd8".to_owned())]);

        let base = build_id("hashA", "counter", &p1, Simulator::Icarus, Trace::Fst);
        assert_eq!(
            base,
            build_id("hashA", "counter", &p1, Simulator::Icarus, Trace::Fst)
        );
        assert_ne!(
            base,
            build_id("hashB", "counter", &p1, Simulator::Icarus, Trace::Fst)
        );
        assert_ne!(
            base,
            build_id("hashA", "other", &p1, Simulator::Icarus, Trace::Fst)
        );
        assert_ne!(
            base,
            build_id("hashA", "counter", &p2, Simulator::Icarus, Trace::Fst)
        );
        assert_ne!(
            base,
            build_id("hashA", "counter", &p1, Simulator::Verilator, Trace::Fst)
        );
        assert_ne!(
            base,
            build_id("hashA", "counter", &p1, Simulator::Icarus, Trace::Vcd)
        );
    }

    #[test]
    fn manifest_builder_rejects_missing_sim_profile_unknown_module_and_inout_ports() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (input a, output b) {\n    always {\n        b = a\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let out =
            std::env::temp_dir().join(format!("alchitry-sim-manifest-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&out);
        let staged = stage(&mut workspace, out.join("staged")).unwrap();

        workspace
            .upsert_file(
                "has_inout.luc",
                "module has_inout (inout io) {}\n",
                FileRole::Source,
            )
            .unwrap();

        let mut no_sim_tc = test_toolchain();
        no_sim_tc.installed.profiles = vec![Profile::Ice40];
        assert!(matches!(
            ManifestBuilder::new(&staged, &no_sim_tc, out.join("run")),
            Err(SimError::MissingProfile("sim"))
        ));

        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Sim];
        let mut builder = ManifestBuilder::new(&staged, &tc, out.join("run")).unwrap();

        let unknown_err = builder
            .target(
                &mut workspace,
                "does_not_exist",
                &BTreeMap::new(),
                Simulator::Icarus,
                Vec::new(),
            )
            .unwrap_err();
        assert!(matches!(unknown_err, SimError::InvalidTarget(_)));

        let inout_err = builder
            .target(
                &mut workspace,
                "has_inout",
                &BTreeMap::new(),
                Simulator::Icarus,
                Vec::new(),
            )
            .unwrap_err();
        assert!(
            matches!(inout_err, SimError::InvalidTarget(ref errs) if errs.iter().any(|e| e.contains("inout"))),
            "{inout_err:?}"
        );

        let _ = std::fs::remove_dir_all(out);
    }

    #[test]
    fn manifest_builder_elaborates_parameterized_sv_target_with_overrides_and_packed_struct() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "sv_mod.sv",
                r#"typedef struct packed {
    logic [3:0] tag;
    logic [7:0] payload;
} sv_pkt_t;

module sv_param_dut #(
    parameter int W = 8
) (
    input  logic [W-1:0] data_in,
    output logic [W-1:0] data_out,
    output sv_pkt_t pkt
);
    assign data_out = data_in;
    assign pkt = '0;
endmodule

module sv_req_param #(
    parameter int REQ_W
) (
    input  logic [REQ_W-1:0] a,
    output logic [REQ_W-1:0] b
);
    assign b = a;
endmodule
"#,
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("sv_param_dut".to_owned()));

        let out = std::env::temp_dir().join(format!(
            "alchitry-sim-sv-manifest-unit-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&out);
        let staged = stage(&mut workspace, out.join("staged")).unwrap();

        let mut tc = test_toolchain();
        tc.installed.profiles = vec![Profile::Sim];
        let mut builder = ManifestBuilder::new(&staged, &tc, out.join("run")).unwrap();

        // Default parameter elaboration: W=8, packed struct preserved with exact MSB-first offsets.
        let default_manifest = builder
            .target(
                &mut workspace,
                "sv_param_dut",
                &BTreeMap::new(),
                Simulator::Icarus,
                Vec::new(),
            )
            .expect("default SV target manifest");
        let data_in = default_manifest
            .ports
            .iter()
            .find(|p| p.sv_name == "data_in")
            .unwrap();
        assert_eq!(data_in.bits, 8);
        let pkt = default_manifest
            .ports
            .iter()
            .find(|p| p.sv_name == "pkt")
            .unwrap();
        assert_eq!(pkt.bits, 12);
        assert_eq!(
            pkt.layout,
            Layout::Struct {
                members: vec![
                    ("tag".to_owned(), 8, 4, false, Layout::Bits),
                    ("payload".to_owned(), 0, 8, false, Layout::Bits),
                ],
            }
        );

        // Parameter override elaboration: W=12 resolves port widths dynamically.
        let override_manifest = builder
            .target(
                &mut workspace,
                "sv_param_dut",
                &BTreeMap::from([("W".to_owned(), serde_json::json!(12))]),
                Simulator::Icarus,
                Vec::new(),
            )
            .expect("overridden SV target manifest");
        let data_in_12 = override_manifest
            .ports
            .iter()
            .find(|p| p.sv_name == "data_in")
            .unwrap();
        assert_eq!(data_in_12.bits, 12);
        let data_out_12 = override_manifest
            .ports
            .iter()
            .find(|p| p.sv_name == "data_out")
            .unwrap();
        assert_eq!(data_out_12.bits, 12);

        // Missing required parameter on SV module fails with InvalidTarget.
        let missing_req = builder
            .target(
                &mut workspace,
                "sv_req_param",
                &BTreeMap::new(),
                Simulator::Icarus,
                Vec::new(),
            )
            .unwrap_err();
        assert!(
            matches!(missing_req, SimError::InvalidTarget(ref errs) if errs.iter().any(|e| e.contains("REQ_W"))),
            "{missing_req:?}"
        );

        // Supplying required parameter succeeds.
        let req_ok = builder
            .target(
                &mut workspace,
                "sv_req_param",
                &BTreeMap::from([("REQ_W".to_owned(), serde_json::json!(6))]),
                Simulator::Icarus,
                Vec::new(),
            )
            .expect("SV target with supplied required param");
        assert_eq!(
            req_ok.ports.iter().find(|p| p.sv_name == "a").unwrap().bits,
            6
        );

        let _ = std::fs::remove_dir_all(out);
    }
}
