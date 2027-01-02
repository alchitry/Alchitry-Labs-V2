use std::{
    collections::{BTreeMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::Arc,
};

use astli::{
    parse::parse_expanded,
    preproc::{Build, Session},
    sema::{Design, Elaboration, Hierarchy, ParameterValue, ScopeKind, SymbolKind, SymbolRef},
    text::clean,
};

use crate::{OverlayReader, SvBits, SvSource, sv_bits};

/// Parameter specification for a synthetic Lucid module stub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LucidStubParam {
    /// Original Lucid parameter name.
    pub lucid_name: String,
    /// SystemVerilog parameter name emitted by `lucid_sv` (mangled with `L_` if reserved).
    pub sv_name: String,
    /// SV default expression, or [`REQUIRED_PARAM_SENTINEL`] when required.
    pub default_expr: String,
}

impl LucidStubParam {
    pub fn same(name: impl Into<String>, default_expr: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            sv_name: name.clone(),
            lucid_name: name,
            default_expr: default_expr.into(),
        }
    }
}

/// Parameter-only stub specification for a Lucid module so `astli` can
/// elaborate SystemVerilog instantiations of it without modifying any SV files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LucidStubSpec {
    /// Original Lucid module name.
    pub name: String,
    /// SystemVerilog module name emitted by `lucid_sv` (mangled with `L_` if reserved).
    pub sv_name: String,
    /// Parameters with Lucid + SV names and default expressions.
    pub params: Vec<LucidStubParam>,
}

/// Concrete parameter override for an SV module instantiated from Lucid, used
/// to probe transitive Lucid -> SV -> Lucid instantiations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvRootOverride {
    pub module: String,
    pub params: Vec<(String, String)>,
}

/// Concrete instantiation of a Lucid module discovered inside SystemVerilog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvLucidInstantiation {
    pub module: String,
    /// Explicitly overridden parameters resolved by `astli` (omitting untouched
    /// defaults so Lucid evaluates dependent defaults natively).
    pub params: Vec<(String, SvBits)>,
}

/// Sentinel default value emitted for required Lucid parameters in SV stubs so
/// explicit SV overrides (including `0`) are distinguished from untouched defaults.
pub const REQUIRED_PARAM_SENTINEL: &str = "32'sh7fff_fffe";

pub fn discover_lucid_instantiations(
    sources: &[SvSource],
    headers: &[SvSource],
    lucid_stubs: &[LucidStubSpec],
    sv_root_overrides: &[SvRootOverride],
) -> Vec<SvLucidInstantiation> {
    discover_lucid_instantiations_with_config(
        sources,
        headers,
        lucid_stubs,
        sv_root_overrides,
        &[],
        &[],
        &[],
    )
}

pub fn discover_lucid_instantiations_with_config(
    sources: &[SvSource],
    headers: &[SvSource],
    lucid_stubs: &[LucidStubSpec],
    sv_root_overrides: &[SvRootOverride],
    defines: &[(String, String)],
    extra_include_dirs: &[PathBuf],
    extra_sources: &[SvSource],
) -> Vec<SvLucidInstantiation> {
    if sources.is_empty() || lucid_stubs.is_empty() {
        return Vec::new();
    }
    catch_unwind(AssertUnwindSafe(|| {
        discover_inner(
            sources,
            headers,
            lucid_stubs,
            sv_root_overrides,
            defines,
            extra_include_dirs,
            extra_sources,
        )
    }))
    .unwrap_or_default()
}

fn discover_inner(
    sources: &[SvSource],
    headers: &[SvSource],
    lucid_stubs: &[LucidStubSpec],
    sv_root_overrides: &[SvRootOverride],
    defines: &[(String, String)],
    extra_include_dirs: &[PathBuf],
    extra_sources: &[SvSource],
) -> Vec<SvLucidInstantiation> {
    let stub_by_sv: std::collections::HashMap<&str, &LucidStubSpec> = lucid_stubs
        .iter()
        .map(|s| (s.sv_name.as_str(), s))
        .collect();
    let overridden_sv_modules: HashSet<&str> = sv_root_overrides
        .iter()
        .map(|o| o.module.as_str())
        .collect();

    let mut stub_text = String::new();
    for stub in lucid_stubs {
        stub_text.push_str("module ");
        stub_text.push_str(&stub.sv_name);
        if !stub.params.is_empty() {
            stub_text.push_str(" #(\n");
            for (idx, param) in stub.params.iter().enumerate() {
                let comma = if idx + 1 < stub.params.len() { "," } else { "" };
                stub_text.push_str(&format!(
                    "    parameter {} = {}{comma}\n",
                    param.sv_name, param.default_expr
                ));
            }
            stub_text.push(')');
        }
        stub_text.push_str(" ();\nendmodule\n\n");
    }

    let mut probe_text = String::new();
    let mut probe_names = HashSet::new();
    for (idx, root) in sv_root_overrides.iter().enumerate() {
        let probe_name = format!("__alchitry_mono_probe_{idx}");
        probe_text.push_str(&format!("module {probe_name};\n    {}", root.module));
        if !root.params.is_empty() {
            probe_text.push_str(" #(");
            for (pidx, (pname, expr)) in root.params.iter().enumerate() {
                if pidx > 0 {
                    probe_text.push_str(", ");
                }
                probe_text.push_str(&format!(".{pname}({expr})"));
            }
            probe_text.push(')');
        }
        probe_text.push_str(" u_probe ();\nendmodule\n\n");
        probe_names.insert(probe_name);
    }

    let user_source_count = sources.len();
    let mut all_sources = sources.to_vec();
    all_sources.extend(extra_sources.iter().cloned());
    all_sources.push(SvSource {
        file: alchitry_diagnostics::synthetic_files::SV_ADAPTER_LUCID_STUBS,
        path: PathBuf::from(alchitry_diagnostics::synthetic_files::SV_LUCID_STUBS_PATH),
        text: stub_text,
    });
    let probe_file_index = if !probe_text.is_empty() {
        let idx = all_sources.len();
        all_sources.push(SvSource {
            file: alchitry_diagnostics::synthetic_files::SV_PROBES,
            path: PathBuf::from(alchitry_diagnostics::synthetic_files::SV_PROBES_PATH),
            text: probe_text,
        });
        Some(idx)
    } else {
        None
    };

    let reader = OverlayReader::new(all_sources.iter().chain(headers));
    let mut build = Build::new().include_files(
        all_sources
            .iter()
            .chain(headers)
            .map(|source| source.path.clone())
            .collect::<Vec<_>>(),
    );
    let mut include_dirs = Vec::new();
    for dir in extra_include_dirs {
        let cleaned = clean(dir);
        if !include_dirs.contains(&cleaned) {
            include_dirs.push(cleaned);
        }
    }
    for source in all_sources.iter().chain(headers) {
        if let Some(parent) = source.path.parent()
            && !parent.as_os_str().is_empty()
        {
            let parent = clean(parent);
            if !include_dirs.contains(&parent) {
                include_dirs.push(parent);
            }
        }
    }
    for include_dir in include_dirs {
        build = build.include_dir(include_dir);
    }
    for (name, value) in defines {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            build = build.define(trimmed, value.as_str());
        }
    }

    let mut session = Session::reading(&reader).building(build);
    let session_files: Vec<_> = all_sources
        .iter()
        .map(|source| session.add(source.path.clone(), source.text.clone()))
        .collect();

    let mut hirs = Vec::with_capacity(session_files.len());
    for file in &session_files {
        let expanded = session.expand(*file);
        let parsed = parse_expanded(&session, &expanded.tokens);
        hirs.push(Arc::new(astli::sema::lower(&parsed)));
    }
    let design = Arc::new(Design::new(hirs));
    let elaboration = Elaboration::new(Arc::clone(&design));

    // Find which real SV modules are instantiated by another real SV module so
    // we seed elaboration from SV roots + synthetic probes without triggering
    // spurious default-parameter instantiations from inner parameterized SV helpers.
    let mut instantiated_in_sv = HashSet::<String>::new();
    for (file, hir) in design.files() {
        if file.index() >= user_source_count {
            continue;
        }
        for (_, sym) in hir.symbols() {
            if let SymbolKind::Instance(inst) = &sym.kind {
                instantiated_in_sv.insert(inst.definition.text.to_string());
            }
        }
    }

    let mut root_bodies = Vec::new();
    for (file, hir) in design.files() {
        let is_probe_file = Some(file.index()) == probe_file_index;
        if !is_probe_file && file.index() >= user_source_count {
            continue;
        }
        for (_, scope) in hir.scopes() {
            if scope.kind != ScopeKind::Definition
                || !scope
                    .parent
                    .is_some_and(|parent| hir[parent].kind == ScopeKind::File)
            {
                continue;
            }
            let Some(owner) = scope.owner else {
                continue;
            };
            let symbol_ref = SymbolRef {
                file,
                symbol: owner,
            };
            let name = design.symbol(symbol_ref).name.text.as_ref();
            let should_seed = if is_probe_file {
                probe_names.contains(name)
            } else {
                !instantiated_in_sv.contains(name) && !overridden_sv_modules.contains(name)
            };
            if should_seed && let Some(body) = elaboration.body(symbol_ref) {
                root_bodies.push(body);
            }
        }
    }

    if root_bodies.is_empty() {
        return Vec::new();
    }

    let hierarchy = Hierarchy::new(&elaboration, &root_bodies);
    let mut seen =
        BTreeMap::<(String, Vec<(String, Vec<bool>, bool)>), SvLucidInstantiation>::new();

    for body in &hierarchy.bodies {
        let Some(definition) = &body.definition else {
            continue;
        };
        if definition.keyword != "module" {
            continue;
        }
        let sv_mod_name = definition.name.as_ref();
        let Some(stub) = stub_by_sv.get(sv_mod_name) else {
            continue;
        };
        let lucid_mod_name = &stub.name;
        let mut params = Vec::new();
        for param in &definition.parameters {
            if param.local || param.default {
                continue;
            }
            if let ParameterValue::Value { value, .. } = &param.value
                && let Some(bits) = sv_bits(value)
            {
                let lucid_param_name = stub
                    .params
                    .iter()
                    .find(|p| p.sv_name == param.name.as_ref())
                    .map(|p| p.lucid_name.clone())
                    .unwrap_or_else(|| param.name.to_string());
                params.push((lucid_param_name, bits));
            }
        }
        params.sort_by(|a, b| a.0.cmp(&b.0));
        let key_params = params
            .iter()
            .map(|(k, v)| (k.clone(), v.bits.clone(), v.signed))
            .collect();
        seen.entry((lucid_mod_name.clone(), key_params))
            .or_insert_with(|| SvLucidInstantiation {
                module: lucid_mod_name.clone(),
                params,
            });
    }

    seen.into_values().collect()
}

#[cfg(test)]
mod tests {
    use alchitry_diagnostics::FileId;

    use super::*;

    fn bits_to_u64(bits: &SvBits) -> u64 {
        bits.bits
            .iter()
            .enumerate()
            .fold(0u64, |acc, (i, &b)| acc | (u64::from(b) << i))
    }

    #[test]
    fn discovers_named_positional_generate_and_nested_sv_instantiations() {
        let sv_src = SvSource {
            file: FileId(1),
            path: PathBuf::from("sv_top.sv"),
            text: r#"
module sv_sub #(parameter W = 8) (input logic clk);
    counter #(.SIZE(W), .DIV(2)) u_c (.clk(clk));
endmodule

module sv_top (input logic clk);
    counter u_def (.clk(clk));
    counter #(12) u_pos (.clk(clk));
    sv_sub #(.W(16)) u_sub (.clk(clk));
    genvar i;
    generate
        for (i = 1; i <= 2; i = i + 1) begin : g
            counter #(.SIZE(4 * i + 1)) u_gen (.clk(clk));
        end
    endgenerate
endmodule
"#
            .to_owned(),
        };
        let stubs = vec![LucidStubSpec {
            name: "counter".to_owned(),
            sv_name: "counter".to_owned(),
            params: vec![
                LucidStubParam::same("SIZE", "8"),
                LucidStubParam::same("DIV", "0"),
            ],
        }];

        let found = discover_lucid_instantiations(&[sv_src], &[], &stubs, &[]);
        let summary: Vec<(String, Vec<(String, u64)>)> = found
            .iter()
            .map(|inst| {
                (
                    inst.module.clone(),
                    inst.params
                        .iter()
                        .map(|(k, v)| (k.clone(), bits_to_u64(v)))
                        .collect(),
                )
            })
            .collect();

        assert!(
            summary.contains(&("counter".into(), vec![])),
            "{summary:#?}"
        );
        assert!(
            summary.contains(&("counter".into(), vec![("SIZE".into(), 12)])),
            "{summary:#?}"
        );
        assert!(
            summary.contains(&(
                "counter".into(),
                vec![("DIV".into(), 2), ("SIZE".into(), 16)]
            )),
            "{summary:#?}"
        );
        assert!(
            summary.contains(&("counter".into(), vec![("SIZE".into(), 5)])),
            "{summary:#?}"
        );
        assert!(
            summary.contains(&("counter".into(), vec![("SIZE".into(), 9)])),
            "{summary:#?}"
        );
        // Should NOT spuriously emit sv_sub's unused default (W=8, DIV=2)
        assert!(
            !summary.contains(&(
                "counter".into(),
                vec![("DIV".into(), 2), ("SIZE".into(), 8)]
            )),
            "unexpected unused sv_sub default: {summary:#?}"
        );
    }

    #[test]
    fn discovers_lucid_to_sv_to_lucid_via_probe_override() {
        let sv_mid = SvSource {
            file: FileId(1),
            path: PathBuf::from("sv_mid.sv"),
            text: r#"
module sv_mid #(parameter WIDTH = 8) (input logic clk);
    lucid_leaf #(.SIZE(WIDTH + 4)) u_leaf (.clk(clk));
endmodule
"#
            .to_owned(),
        };
        let stubs = vec![LucidStubSpec {
            name: "lucid_leaf".to_owned(),
            sv_name: "lucid_leaf".to_owned(),
            params: vec![LucidStubParam::same("SIZE", "8")],
        }];
        let probes = vec![SvRootOverride {
            module: "sv_mid".to_owned(),
            params: vec![("WIDTH".to_owned(), "20".to_owned())],
        }];

        let found = discover_lucid_instantiations(&[sv_mid], &[], &stubs, &probes);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(found[0].module, "lucid_leaf");
        assert_eq!(found[0].params.len(), 1);
        assert_eq!(found[0].params[0].0, "SIZE");
        assert_eq!(bits_to_u64(&found[0].params[0].1), 24);
    }

    #[test]
    fn maps_l_mangled_sv_reserved_keyword_stubs_back_to_lucid_names() {
        let sv_top = SvSource {
            file: FileId(1),
            path: PathBuf::from("top.sv"),
            text: r#"
module top (input logic clk);
    L_byte #(.L_type(12)) u_b (.clk(clk));
endmodule
"#
            .to_owned(),
        };
        let stubs = vec![LucidStubSpec {
            name: "byte".to_owned(),
            sv_name: "L_byte".to_owned(),
            params: vec![LucidStubParam {
                lucid_name: "type".to_owned(),
                sv_name: "L_type".to_owned(),
                default_expr: "8".to_owned(),
            }],
        }];

        let found = discover_lucid_instantiations(&[sv_top], &[], &stubs, &[]);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(found[0].module, "byte");
        assert_eq!(found[0].params.len(), 1);
        assert_eq!(found[0].params[0].0, "type");
        assert_eq!(bits_to_u64(&found[0].params[0].1), 12);
    }
}
