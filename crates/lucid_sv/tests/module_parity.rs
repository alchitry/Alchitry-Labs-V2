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

    for node in child_nodes {
        let expected = module_types_in(&db, project, child_id, node.env);
        let interface = module_interface(&db, project, node.module, node.env);
        let expected_param = expected
            .params
            .iter()
            .find(|(name, _)| name == "P")
            .map(|(_, value)| value)
            .unwrap_or_else(|| panic!("missing concrete P for {}", node.path));
        let actual_module = sv
            .modules
            .iter()
            .filter(|module| module.name == "parameter_child")
            .find(|module| {
                module
                    .params
                    .iter()
                    .find(|param| param.name == "P")
                    .and_then(|param| param.default.as_ref())
                    .is_some_and(|bits| matches_bits(expected_param, bits))
            })
            .unwrap_or_else(|| panic!("no SV specialization matching {}", node.path));

        let sv_param = actual_module
            .params
            .iter()
            .find(|param| param.name == "P")
            .unwrap()
            .default
            .as_ref()
            .unwrap();
        assert_bits(
            expected_param,
            sv_param,
            &format!("{} parameter P", node.path),
        );

        for port in &interface.ports {
            let sv_port = actual_module
                .ports
                .iter()
                .find(|sv_port| sv_port.name == port.name)
                .unwrap_or_else(|| panic!("missing SV port {} at {}", port.name, node.path));
            let expected_width = port.width.clone();
            let actual_width = match &sv_port.ty {
                SvType::Bits(width) => Width::Bits(*width),
                SvType::Array(size, element) => match element.as_ref() {
                    SvType::Bits(width) => Width::Array(*size, Box::new(Width::Bits(*width))),
                    _ => panic!("unsupported SV port type {:?}", sv_port.ty),
                },
                SvType::Unknown => Width::Unknown,
            };
            assert_eq!(
                actual_width, expected_width,
                "{} port {}",
                node.path, port.name
            );
        }

        for constant in child_ast
            .body()
            .unwrap()
            .stats()
            .filter_map(|stat| match stat {
                ast::Stat::Const(constant) => Some(constant),
                _ => None,
            })
        {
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
            let actual_value = actual_module
                .params
                .iter()
                .find(|param| param.local && param.name == name)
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

    for (name, value) in &types.params {
        let actual = sv_module
            .params
            .iter()
            .find(|param| param.name == *name)
            .and_then(|param| param.default.as_ref())
            .unwrap_or_else(|| panic!("missing SV parameter {name}"));
        assert_bits(value, actual, &format!("counter parameter {name}"));
    }
    for port in &interface.ports {
        let actual = sv_module
            .ports
            .iter()
            .find(|sv_port| sv_port.name == port.name)
            .unwrap_or_else(|| panic!("missing SV port {}", port.name));
        assert_eq!(
            actual.ty,
            match port.width {
                Width::Bits(width) => SvType::Bits(width),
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
    let types = module_types_in(&db, project, module_id, env);
    let interface = module_interface(&db, project, ModuleRef::Lucid(module_id), env);
    let sv_module = sv
        .modules
        .iter()
        .find(|module| module.name == "bin_to_dec")
        .expect("translated bin_to_dec module");

    for (name, value) in &types.params {
        let actual = sv_module
            .params
            .iter()
            .find(|param| param.name == *name)
            .and_then(|param| param.default.as_ref())
            .unwrap_or_else(|| panic!("missing SV parameter {name}"));
        assert_bits(value, actual, &format!("bin_to_dec parameter {name}"));
    }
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
fn reverse_expression_retains_width_and_parses_as_systemverilog() {
    let text = "module reverse_test (input data[8], output result[8]) {\n    always {\n        result = $reverse(data)\n    }\n}\n";
    let parsed = parse(text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());

    let db = AnalysisDatabase::default();
    let source = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("reverse_test.luc"),
        text.to_owned(),
    );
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
    let file = translation
        .files
        .iter()
        .find(|file| file.name == "reverse_test.sv")
        .unwrap();
    assert!(
        file.text.contains("result = _R_reverse_0(data)"),
        "{}",
        file.text
    );
    assert!(
        file.text.contains("for (i = 0; i < (8); i = i + 1)"),
        "{}",
        file.text
    );
    assert!(!file.text.contains("{<<"), "{}", file.text);
    let analysis = analyze(
        &[SvSource {
            file: FileId(2),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        }],
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    assert!(
        analysis
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "SystemVerilog diagnostics: {:#?}",
        analysis.diagnostics
    );
    assert!(
        analysis
            .modules
            .iter()
            .find(|module| module.name == "reverse_test")
            .is_some_and(|module| { module.ports.iter().all(|port| port.ty == SvType::Bits(8)) })
    );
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
    match ty {
        SvType::Bits(width) => Some(*width),
        SvType::Array(size, element) => sv_type_bit_count(element)?.checked_mul(*size),
        SvType::Unknown => None,
    }
}

fn lucid_type_bit_count(width: &Width) -> Option<u32> {
    match width {
        Width::Bits(width) => Some(*width),
        Width::Array(size, element) => lucid_type_bit_count(element)?.checked_mul(*size),
        Width::Struct(_) | Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}
