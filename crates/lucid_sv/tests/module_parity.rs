use std::path::PathBuf;

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::value::{Bit, ExprInfo, Value, Width};
use lucid_analysis::{
    AnalysisDatabase, ModuleRef, Project, SourceFile, default_env, elaborate, module_interface,
    module_types, module_types_in, project_index,
};
use lucid_syntax::{ast, parse};
use sv_adapter::{SvBits, SvOptions, SvSource, SvType, analyze};

const SOURCE: &str = r#"
module parameter_child #(P = 8d4) (
    input data[P],
    output result[P + 1]
) {
    const PLUS = P + 1
    const MINUS = P - 1
    const TIMES = P * 2
    const SHIFT = P << 2
    const LOG = $clog2(P)
    const INV = ~P
    const CAT = c{P, P}
}

module top() {
    sig data_small[4]
    sig result_small[5]
    sig data_ten[10]
    sig result_ten[11]
    sig result_ten_wide[11]
    sig result_ten_narrow[11]

    parameter_child default_child(.data(data_small), .result(result_small))
    parameter_child ten_unsized(.data(data_ten), .result(result_ten), #P(10))
    parameter_child ten_wide(.data(data_ten), .result(result_ten_wide), #P(8d10))
    parameter_child ten_narrow(.data(data_ten), .result(result_ten_narrow), #P(4d10))
}
"#;

#[test]
fn concrete_parameter_instances_match_sv_parameter_constant_and_port_types() {
    let db = AnalysisDatabase::default();
    let source = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("parameter_parity.luc"),
        SOURCE.to_owned(),
    );
    let project = Project::new(
        &db,
        vec![source],
        Vec::new(),
        Vec::new(),
        Some("top".to_owned()),
    );
    let parse = parse(SOURCE);
    assert!(parse.errors().is_empty(), "{}", parse.debug_tree());

    let translated = lucid_sv::translate(&db, project);
    assert!(
        translated
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "translator diagnostics: {:#?}",
        translated.diagnostics
    );
    let sv_sources = translated
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| SvSource {
            file: FileId(100 + index as u32),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        })
        .collect::<Vec<_>>();
    let sv = analyze(
        &sv_sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    let errors = sv
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "SystemVerilog errors: {errors:#?}");

    let index = project_index(&db, project);
    let child_id = match index
        .modules
        .iter()
        .find(|(name, _)| name == "parameter_child")
    {
        Some((_, ModuleRef::Lucid(module))) => *module,
        other => panic!("missing Lucid module parameter_child: {other:#?}"),
    };
    let elaboration = elaborate(&db, project).as_ref().expect("top elaboration");
    let child_nodes = elaboration
        .root
        .children
        .iter()
        .filter(|node| matches!(node.module, ModuleRef::Lucid(module) if module == child_id))
        .collect::<Vec<_>>();
    assert_eq!(child_nodes.len(), 4);

    let child_ast = parse
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module)
                if module
                    .name()
                    .is_some_and(|name| name.text() == "parameter_child") =>
            {
                Some(module)
            }
            _ => None,
        })
        .unwrap();

    let mapped_names: std::collections::HashSet<&str> = translated
        .name_map
        .modules
        .iter()
        .filter(|entry| entry.lucid_module == "parameter_child")
        .map(|entry| entry.sv_module.as_str())
        .collect();
    assert_eq!(
        mapped_names.len(),
        3,
        "expected 3 distinct specializations (8d4, 4d10/10, 8d10): {mapped_names:#?}"
    );

    for node in child_nodes {
        let expected = module_types_in(&db, project, child_id, node.env);
        let interface = module_interface(&db, project, node.module, node.env);
        let expected_constants: Vec<(String, &ExprInfo)> = child_ast
            .body()
            .unwrap()
            .stats()
            .filter_map(|stat| match stat {
                ast::Stat::Const(constant) => Some(constant),
                _ => None,
            })
            .map(|constant| {
                let name = constant.name().unwrap().text();
                let value_expr = constant.value().unwrap();
                let range = value_expr.syntax().text_range();
                let expected_value = expected
                    .expressions
                    .iter()
                    .find(|expression| {
                        expression.start == u32::from(range.start())
                            && expression.end == u32::from(range.end())
                    })
                    .map(|expression| &expression.info)
                    .unwrap_or_else(|| panic!("no recorded type for {name} at {}", node.path));
                (name, expected_value)
            })
            .collect();

        let actual_module = sv
            .modules
            .iter()
            .filter(|module| mapped_names.contains(module.name.as_str()))
            .find(|module| {
                // Monomorphized specialization has no SV parameter header; match by
                // exact port widths and exact localparam constants (including width-sensitive INV/CAT).
                let ports_ok = interface.ports.iter().all(|port| {
                    module
                        .ports
                        .iter()
                        .find(|sv_port| sv_port.name == port.name)
                        .is_some_and(|sv_port| {
                            let actual_width = match &sv_port.ty {
                                SvType::Bits { width, .. } => Width::Bits(*width),
                                SvType::Array { size, element, .. } => match element.as_ref() {
                                    SvType::Bits { width, .. } => {
                                        Width::Array(*size, Box::new(Width::Bits(*width)))
                                    }
                                    _ => return false,
                                },
                                SvType::Struct { .. } | SvType::Unknown => Width::Unknown,
                            };
                            actual_width == port.width
                        })
                });
                let consts_ok = expected_constants.iter().all(|(name, expected_value)| {
                    module
                        .params
                        .iter()
                        .find(|param| param.local && param.name == *name)
                        .and_then(|param| param.default.as_ref())
                        .is_some_and(|actual_value| matches_bits(expected_value, actual_value))
                });
                ports_ok && consts_ok
            })
            .unwrap_or_else(|| panic!("no SV specialization matching {}", node.path));

        assert!(
            actual_module.params.iter().all(|param| param.local),
            "expected monomorphized {} to omit SV parameters",
            actual_module.name
        );

        for port in &interface.ports {
            let sv_port = actual_module
                .ports
                .iter()
                .find(|sv_port| sv_port.name == port.name)
                .unwrap_or_else(|| panic!("missing SV port {} at {}", port.name, node.path));
            let expected_width = port.width.clone();
            let actual_width = match &sv_port.ty {
                SvType::Bits { width, .. } => Width::Bits(*width),
                SvType::Array { size, element, .. } => match element.as_ref() {
                    SvType::Bits { width, .. } => {
                        Width::Array(*size, Box::new(Width::Bits(*width)))
                    }
                    _ => panic!("unsupported SV port type {:?}", sv_port.ty),
                },
                SvType::Struct { .. } | SvType::Unknown => Width::Unknown,
            };
            assert_eq!(
                actual_width, expected_width,
                "{} port {}",
                node.path, port.name
            );
        }

        for (name, expected_value) in &expected_constants {
            let actual_value = actual_module
                .params
                .iter()
                .find(|param| param.local && param.name == *name)
                .and_then(|param| param.default.as_ref())
                .unwrap_or_else(|| panic!("no evaluated SV localparam {name} at {}", node.path));
            assert_bits(
                expected_value,
                actual_value,
                &format!("{} constant {name}", node.path),
            );
        }
    }
}

#[test]
fn library_counter_defaults_and_interface_match_its_translated_module() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_library/library/components/Miscellaneous/counter.luc");
    let text = std::fs::read_to_string(&path).unwrap();
    let parsed = parse(&text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());

    let db = AnalysisDatabase::default();
    let source = SourceFile::new(&db, FileId(1), path, text);
    let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
    let translation = lucid_sv::translate(&db, project);
    assert!(
        translation
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "translator diagnostics: {:#?}",
        translation.diagnostics
    );
    let sv_sources = translation
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| SvSource {
            file: FileId(100 + index as u32),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        })
        .collect::<Vec<_>>();
    let sv = analyze(
        &sv_sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    let errors = sv
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "SystemVerilog errors: {errors:#?}");

    let index = project_index(&db, project);
    let module_id = match index.modules.iter().find(|(name, _)| name == "counter") {
        Some((_, ModuleRef::Lucid(module))) => *module,
        other => panic!("missing Lucid counter module: {other:#?}"),
    };
    let env = default_env(&db, project, module_id);
    let types = module_types_in(&db, project, module_id, *env);
    let interface = module_interface(&db, project, ModuleRef::Lucid(module_id), *env);
    let sv_module = sv
        .modules
        .iter()
        .find(|module| module.name == "counter")
        .expect("translated counter module");

    assert!(
        sv_module.params.iter().all(|param| param.local),
        "expected monomorphized counter to omit SV parameter header"
    );
    for port in &interface.ports {
        let actual = sv_module
            .ports
            .iter()
            .find(|sv_port| sv_port.name == port.name)
            .unwrap_or_else(|| panic!("missing SV port {}", port.name));
        assert_eq!(
            match actual.ty {
                SvType::Bits { width, .. } => width,
                ref other => panic!("unexpected SV counter port type {other:?}"),
            },
            match port.width {
                Width::Bits(width) => width,
                ref width => panic!("unexpected Lucid counter width {width:?}"),
            },
            "counter port {}",
            port.name
        );
    }

    let module_ast = parsed
        .tree()
        .items()
        .find_map(|item| match item {
            ast::Item::Module(module)
                if module.name().is_some_and(|name| name.text() == "counter") =>
            {
                Some(module)
            }
            _ => None,
        })
        .unwrap();
    for constant in module_ast
        .body()
        .unwrap()
        .stats()
        .filter_map(|stat| match stat {
            ast::Stat::Const(constant) => Some(constant),
            _ => None,
        })
    {
        let name = constant.name().unwrap().text();
        let expression = constant.value().unwrap();
        let range = expression.syntax().text_range();
        let expected = types
            .expressions
            .iter()
            .find(|expression| {
                expression.start == u32::from(range.start())
                    && expression.end == u32::from(range.end())
            })
            .map(|expression| &expression.info)
            .unwrap();
        let actual = sv_module
            .params
            .iter()
            .find(|param| param.local && param.name == name)
            .and_then(|param| param.default.as_ref())
            .unwrap_or_else(|| panic!("missing SV counter constant {name}"));
        assert_bits(expected, actual, &format!("counter constant {name}"));
    }

    assert!(
        types.declarations.iter().any(|declaration| {
            declaration.name == "value" && declaration.width == Width::Bits(8)
        })
    );
    assert!(
        module_types(&db, project, module_id)
            .params
            .iter()
            .all(|(_, value)| value.width() == Width::Unknown)
    );
}

#[test]
fn library_bin_to_dec_parameters_and_multidimensional_ports_match_sv() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_library/library/components/Miscellaneous/bin_to_dec.luc");
    let text = std::fs::read_to_string(&path).unwrap();
    let parsed = parse(&text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());

    let db = AnalysisDatabase::default();
    let source = SourceFile::new(&db, FileId(1), path, text);
    let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
    let translation = lucid_sv::translate(&db, project);
    assert!(
        translation
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "translator diagnostics: {:#?}",
        translation.diagnostics
    );
    let sv_sources = translation
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| SvSource {
            file: FileId(100 + index as u32),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        })
        .collect::<Vec<_>>();
    let sv = analyze(
        &sv_sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    let errors = sv
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "SystemVerilog errors: {errors:#?}");

    let index = project_index(&db, project);
    let module_id = match index.modules.iter().find(|(name, _)| name == "bin_to_dec") {
        Some((_, ModuleRef::Lucid(module))) => *module,
        other => panic!("missing Lucid bin_to_dec module: {other:#?}"),
    };
    let env = *default_env(&db, project, module_id);
    let interface = module_interface(&db, project, ModuleRef::Lucid(module_id), env);
    let sv_module = sv
        .modules
        .iter()
        .find(|module| module.name == "bin_to_dec")
        .expect("translated bin_to_dec module");

    assert!(
        sv_module.params.iter().all(|param| param.local),
        "expected monomorphized bin_to_dec to omit SV parameter header"
    );
    for port in &interface.ports {
        let actual = sv_module
            .ports
            .iter()
            .find(|sv_port| sv_port.name == port.name)
            .unwrap_or_else(|| panic!("missing SV port {}", port.name));
        assert_eq!(
            sv_type_bit_count(&actual.ty),
            lucid_type_bit_count(&port.width),
            "bin_to_dec packed port width {}",
            port.name
        );
    }
}

#[test]
fn cdc_attributes_emit_async_reg_and_populate_name_map() {
    let source_text = r#"
#[cdc_max_delay(src_reg -> sync_reg[0])]
#[false_path(in_sig -> sync_reg)]
module cdc_child (
    input clk,
    input in_sig,
    output out_sig
) {
    .clk(clk) {
        dff src_reg
        #[async_reg]
        dff sync_reg[2]
    }
    always {
        src_reg.d = in_sig
        sync_reg.d[0] = src_reg.q
        sync_reg.d[1] = sync_reg.q[0]
        out_sig = sync_reg.q[1]
    }
}
"#;
    let db = AnalysisDatabase::default();
    let source = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("cdc_child.luc"),
        source_text.to_owned(),
    );
    let project = Project::new(
        &db,
        vec![source],
        Vec::new(),
        Vec::new(),
        Some("cdc_child".to_owned()),
    );
    let translated = lucid_sv::translate(&db, project);
    assert!(
        translated
            .diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "{:#?}",
        translated.diagnostics
    );
    let sv_file = translated
        .files
        .iter()
        .find(|f| f.name == "cdc_child.sv")
        .unwrap();
    assert!(
        sv_file
            .text
            .contains("(* ASYNC_REG = \"TRUE\" *) logic [1:0] D_sync_reg_q = '0;"),
        "{}",
        sv_file.text
    );
    // Verify slang/SV adapter accepts the emitted SV without error.
    let sv = analyze(
        &[SvSource {
            file: FileId(100),
            path: PathBuf::from(&sv_file.name),
            text: sv_file.text.clone(),
        }],
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    let errors: Vec<_> = sv
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    let mod_map = translated
        .name_map
        .modules
        .iter()
        .find(|m| m.lucid_module == "cdc_child")
        .unwrap();
    assert_eq!(mod_map.timing_constraints.len(), 3);
    assert!(matches!(
        &mod_map.timing_constraints[0],
        lucid_sv::ModuleTimingConstraint::AsyncReg {
            endpoint: lucid_sv::TimingEndpoint::Register { sv_name, .. }
        } if sv_name == "D_sync_reg_q"
    ));
    assert!(matches!(
        &mod_map.timing_constraints[1],
        lucid_sv::ModuleTimingConstraint::CdcMaxDelay {
            from: lucid_sv::TimingEndpoint::Register { sv_name: f, .. },
            to: lucid_sv::TimingEndpoint::Register { sv_name: t, indices },
            max_ps: None,
        } if f == "D_src_reg_q" && t == "D_sync_reg_q" && indices == &[0]
    ));
    assert!(matches!(
        &mod_map.timing_constraints[2],
        lucid_sv::ModuleTimingConstraint::FalsePath {
            from: lucid_sv::TimingEndpoint::Port { sv_name: f, .. },
            to: lucid_sv::TimingEndpoint::Register { sv_name: t, .. },
        } if f == "in_sig" && t == "D_sync_reg_q"
    ));
}

fn matches_bits(expected: &ExprInfo, actual: &SvBits) -> bool {
    let Value::Bits(expected) = &expected.value else {
        return false;
    };
    expected.signed == actual.signed
        && expected.bits.len() == actual.bits.len()
        && expected
            .bits
            .iter()
            .zip(&actual.bits)
            .all(|(expected, actual)| match expected {
                Bit::B0 => !actual,
                Bit::B1 => *actual,
                _ => false,
            })
}

fn assert_bits(expected: &ExprInfo, actual: &SvBits, description: &str) {
    assert!(
        matches_bits(expected, actual),
        "{description}: Lucid={expected:#?}, SystemVerilog={actual:#?}"
    );
}

fn sv_type_bit_count(ty: &SvType) -> Option<u32> {
    ty.bit_count()
}

fn lucid_type_bit_count(width: &Width) -> Option<u32> {
    match width {
        Width::Bits(width) => Some(*width),
        Width::Array(size, element) => lucid_type_bit_count(element)?.checked_mul(*size),
        Width::Struct(_) | Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}

#[test]
fn external_sv_unpacked_ports_generate_valid_packed_unpacked_bridges() {
    let ext_sv = r#"
module ext_unpacked (
    input  logic [7:0] din  [0:3],
    output logic [7:0] dout [1:4]
);
    genvar i;
    generate
        for (i = 0; i < 4; i = i + 1) begin : g_copy
            assign dout[1 + i] = din[i];
        end
    endgenerate
endmodule
"#;
    let lucid_src = r#"
module top (
    input  a[4][8],
    input  b[2][4][8],
    output y_direct[4][8],
    output y_body[4][8],
    output y_arr[2][4][8]
) {
    ext_unpacked u_direct(.din(a), .dout(y_direct))
    ext_unpacked u_body
    ext_unpacked u_arr[2](.din(b), .dout(y_arr))

    always {
        u_body.din = a
        y_body = u_body.dout
    }
}
"#;
    let db = AnalysisDatabase::default();
    let ext_interface = lucid_analysis::ModuleInterface {
        name: "ext_unpacked".to_owned(),
        params: Vec::new(),
        ports: vec![
            lucid_analysis::PortInfo {
                name: "din".to_owned(),
                direction: lucid_analysis::Direction::Input,
                signed: false,
                width: Width::Array(4, Box::new(Width::Bits(8))),
                sv_dims: None,
                sv_unpacked_dims: vec!["[0:3]".to_owned()],
                sv_dims_default_only: false,
            },
            lucid_analysis::PortInfo {
                name: "dout".to_owned(),
                direction: lucid_analysis::Direction::Output,
                signed: false,
                width: Width::Array(4, Box::new(Width::Bits(8))),
                sv_dims: None,
                sv_unpacked_dims: vec!["[1:4]".to_owned()],
                sv_dims_default_only: false,
            },
        ],
    };
    let ext_mod = lucid_analysis::ExternalModule::new(&db, ext_interface, None);
    let source = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("top.luc"),
        lucid_src.to_owned(),
    );
    let project = Project::new(
        &db,
        vec![source],
        Vec::new(),
        vec![ext_mod],
        Some("top".to_owned()),
    );
    let translated = lucid_sv::translate(&db, project);
    let errors: Vec<_> = translated
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:#?}");

    let top_sv = &translated
        .files
        .iter()
        .find(|f| f.name == "top.sv")
        .expect("top.sv")
        .text;
    assert!(top_sv.contains("U_M_u_direct_din"), "{top_sv}");
    assert!(top_sv.contains("U_M_u_direct_dout"), "{top_sv}");
    assert!(top_sv.contains("U_M_u_body_din"), "{top_sv}");
    assert!(top_sv.contains("U_M_u_arr_din"), "{top_sv}");
    assert!(top_sv.contains("[(1) +"), "{top_sv}");

    // Verify astli accepts the translated SV together with the external unpacked SV module.
    let analysis = analyze(
        &[
            SvSource {
                file: FileId(10),
                path: PathBuf::from("ext_unpacked.sv"),
                text: ext_sv.to_owned(),
            },
            SvSource {
                file: FileId(11),
                path: PathBuf::from("top.sv"),
                text: top_sv.clone(),
            },
        ],
        &[],
        &SvOptions {
            lint: false,
            top_modules: vec!["top".to_owned()],
            ..SvOptions::default()
        },
    );
    let sv_errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(
        sv_errors.is_empty(),
        "SV errors:\n{sv_errors:#?}\n\n{top_sv}"
    );
}
