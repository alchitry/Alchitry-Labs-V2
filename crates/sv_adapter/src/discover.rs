use std::{
    collections::{BTreeMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::Arc,
};

use alchitry_diagnostics::FileId;
use astli::{
    parse::parse_expanded,
    preproc::{Build, Session},
    sema::{Design, Elaboration, Hierarchy, ParameterValue, ScopeKind, SymbolKind, SymbolRef},
    text::clean,
};

use crate::{OverlayReader, SvBits, SvSource, sv_bits};

/// Parameter-only stub specification for a Lucid module so `astli` can
/// elaborate SystemVerilog instantiations of it without modifying any SV files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LucidStubSpec {
    pub name: String,
    /// `(param_name, sv_default_expr)`. Parameters with no Lucid default use a
    /// sentinel expression so explicit SV overrides (even `0`) are detected.
    pub params: Vec<(String, String)>,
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
    if sources.is_empty() || lucid_stubs.is_empty() {
        return Vec::new();
    }
    catch_unwind(AssertUnwindSafe(|| {
        discover_inner(sources, headers, lucid_stubs, sv_root_overrides)
    }))
    .unwrap_or_default()
}

fn discover_inner(
    sources: &[SvSource],
    headers: &[SvSource],
    lucid_stubs: &[LucidStubSpec],
    sv_root_overrides: &[SvRootOverride],
) -> Vec<SvLucidInstantiation> {
    let stub_names: HashSet<&str> = lucid_stubs.iter().map(|s| s.name.as_str()).collect();
    let overridden_sv_modules: HashSet<&str> = sv_root_overrides
        .iter()
        .map(|o| o.module.as_str())
        .collect();

    let mut stub_text = String::new();
    for stub in lucid_stubs {
        stub_text.push_str("module ");
        stub_text.push_str(&stub.name);
        if !stub.params.is_empty() {
            stub_text.push_str(" #(\n");
            for (idx, (pname, default_expr)) in stub.params.iter().enumerate() {
                let comma = if idx + 1 < stub.params.len() { "," } else { "" };
                stub_text.push_str(&format!("    parameter {pname} = {default_expr}{comma}\n"));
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

    let mut all_sources = sources.to_vec();
    let stub_file_index = all_sources.len();
    all_sources.push(SvSource {
        file: FileId(u32::MAX - 2),
        path: PathBuf::from("__alchitry_lucid_stubs.sv"),
        text: stub_text,
    });
    let probe_file_index = if !probe_text.is_empty() {
        let idx = all_sources.len();
        all_sources.push(SvSource {
            file: FileId(u32::MAX - 1),
            path: PathBuf::from("__alchitry_sv_probes.sv"),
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
        if file.index() == stub_file_index || Some(file.index()) == probe_file_index {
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
        if file.index() == stub_file_index {
            continue;
        }
        let is_probe_file = Some(file.index()) == probe_file_index;
        for (_, scope) in hir.scopes() {
            if scope.kind != ScopeKind::Definition {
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
        let mod_name = definition.name.as_ref();
        if !stub_names.contains(mod_name) {
            continue;
        }
        let mut params = Vec::new();
        for param in &definition.parameters {
            if param.local || param.default {
                continue;
            }
            if let ParameterValue::Value { value, .. } = &param.value
                && let Some(bits) = sv_bits(value)
            {
                params.push((param.name.to_string(), bits));
            }
        }
        params.sort_by(|a, b| a.0.cmp(&b.0));
        let key_params = params
            .iter()
            .map(|(k, v)| (k.clone(), v.bits.clone(), v.signed))
            .collect();
        seen.entry((mod_name.to_owned(), key_params))
            .or_insert_with(|| SvLucidInstantiation {
                module: mod_name.to_owned(),
                params,
            });
    }

    seen.into_values().collect()
}

#[cfg(test)]
mod tests {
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
            params: vec![
                ("SIZE".to_owned(), "8".to_owned()),
                ("DIV".to_owned(), "0".to_owned()),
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
            params: vec![("SIZE".to_owned(), "8".to_owned())],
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
}
