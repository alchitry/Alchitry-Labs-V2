use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

use alchitry_diagnostics::FileId;
use lucid_analysis::{
    AnalysisDatabase, Project, Scope, SourceFile,
    eval::{EvalDiagnostic, Evaluator},
    value::{Bit, BitList, Constness, ExprInfo, Value, Width},
};
use lucid_syntax::{ast, parse};
use num_bigint::BigInt;
use serde_json::Value as JsonValue;
use sv_adapter::{SvAnalysis, SvBits, SvOptions, SvParam, SvSource, analyze};

#[derive(Clone)]
pub struct Input {
    pub name: String,
    pub width: u32,
    pub signed: bool,
    pub value: BigInt,
    pub eval_known: bool,
}

impl Input {
    pub fn new(name: &str, width: u32, signed: bool, value: i64) -> Self {
        Self {
            name: name.to_owned(),
            width,
            signed,
            value: BigInt::from(value),
            eval_known: false,
        }
    }

    pub fn known(name: &str, width: u32, signed: bool, value: i64) -> Self {
        Self {
            eval_known: true,
            ..Self::new(name, width, signed, value)
        }
    }
}

pub struct ExpressionCase {
    pub name: String,
    pub expression: String,
    pub inputs: Vec<Input>,
}

pub struct ExpressionResult {
    pub expected: ExprInfo,
    pub actual: SvBits,
    pub assigned: SvBits,
    pub slang_actual: Option<SvBits>,
    pub slang_assigned: Option<SvBits>,
}

pub fn check_expression_cases(cases: &[ExpressionCase]) -> Vec<ExpressionResult> {
    let lucid_text = cases
        .iter()
        .map(|case| {
            let ports = case
                .inputs
                .iter()
                .map(|input| {
                    format!(
                        "    {}input {}[{}]",
                        if input.signed { "signed " } else { "" },
                        input.name,
                        input.width
                    )
                })
                .chain(std::iter::once("    output out[256]".to_owned()))
                .collect::<Vec<_>>()
                .join(",\n");
            format!(
                "module {} (\n{ports}\n) {{\n    always {{\n        out = {}\n    }}\n}}\n",
                case.name, case.expression
            )
        })
        .collect::<String>();
    let parsed = parse(&lucid_text);
    assert!(parsed.errors().is_empty(), "{}", parsed.debug_tree());

    let db = AnalysisDatabase::default();
    let file = SourceFile::new(
        &db,
        FileId(1),
        PathBuf::from("expression_parity.luc"),
        lucid_text.clone(),
    );
    let project = Project::new(&db, vec![file], Vec::new(), Vec::new(), None);
    let translated = lucid_sv::translate(&db, project);
    assert!(
        translated
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
        "translator diagnostics: {:#?}",
        translated.diagnostics
    );

    let modules = parsed
        .tree()
        .items()
        .filter_map(|item| match item {
            ast::Item::Module(module) => Some(module),
            _ => None,
        })
        .map(|module| (module.name().unwrap().text(), module))
        .collect::<std::collections::HashMap<_, _>>();

    let mut wrappers = String::new();
    let mut expected = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let module = &modules[&case.name];
        let expression = module
            .syntax()
            .descendants()
            .filter_map(ast::AssignStat::cast)
            .find(|assignment| {
                assignment
                    .target()
                    .and_then(|target| target.name())
                    .is_some_and(|name| name.text() == "out")
            })
            .and_then(|assignment| assignment.value())
            .expect("generated assignment expression");
        let mut scope = Scope::default();
        for input in &case.inputs {
            let bits = BitList::from_bigint(&input.value, input.width, input.signed);
            let constness = if input.eval_known {
                Constness::Known
            } else {
                Constness::Dynamic
            };
            scope.add_port(
                input.name.clone(),
                ExprInfo::new(Value::Bits(bits), constness),
            );
        }
        let mut diagnostics: Vec<EvalDiagnostic> = Vec::new();
        let value = Evaluator::new(&scope, &mut diagnostics).evaluate(&expression);
        assert!(
            diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{}: {diagnostics:#?}",
            case.expression
        );
        let Value::Bits(_) = &value.value else {
            panic!("{} did not evaluate to bits: {value:#?}", case.expression);
        };
        let width = match value.width() {
            Width::Bits(width) => width,
            width => panic!("{} has non-bit width {width:?}", case.expression),
        };
        assert!(width > 0);

        let translated_module = translated
            .files
            .iter()
            .find(|file| file.name == format!("{}.sv", case.name))
            .unwrap_or_else(|| panic!("no translated module for {}", case.name));
        let expression_start = translated_module
            .text
            .find("out = ")
            .map(|position| position + "out = ".len())
            .unwrap_or_else(|| panic!("no output assignment in {}", translated_module.text));
        let expression_end = translated_module.text[expression_start..]
            .find(';')
            .map(|position| expression_start + position)
            .unwrap_or_else(|| panic!("unterminated assignment in {}", translated_module.text));
        let translated_expression = &translated_module.text[expression_start..expression_end];
        let wrapper = format!("parity_{index:03}");
        wrappers.push_str(&format!("module {wrapper};\n"));
        if let Some(fn_start) = translated_module.text.find("    function automatic ")
            && let Some(fn_end) = translated_module.text.rfind("endmodule")
        {
            wrappers.push_str(&translated_module.text[fn_start..fn_end]);
        }
        for input in &case.inputs {
            let input_bits = BitList::from_bigint(&input.value, input.width, input.signed);
            let binary = input_bits
                .bits
                .iter()
                .rev()
                .map(|bit| bit.as_char())
                .collect::<String>();
            wrappers.push_str(&format!(
                "    localparam logic {} [{}:0] {} = {}'sb{};\n",
                if input.signed { "signed" } else { "" },
                input.width - 1,
                input.name,
                input.width,
                binary
            ));
        }
        wrappers.push_str(&format!(
            "    localparam x = {translated_expression};\n    localparam logic [{}:0] y = {translated_expression};\nendmodule\n",
            width + 15
        ));
        expected.push(value);
    }

    let slang_results = slang_expression_results(&translated.files, &wrappers, cases.len());
    let mut sources = translated
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| SvSource {
            file: FileId(100 + index as u32),
            path: PathBuf::from(&file.name),
            text: file.text.clone(),
        })
        .collect::<Vec<_>>();
    sources.push(SvSource {
        file: FileId(10_000),
        path: PathBuf::from("expression_wrappers.sv"),
        text: wrappers,
    });
    let analysis = analyze(
        &sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    assert_no_sv_errors(&analysis);

    cases
        .iter()
        .enumerate()
        .map(|(index, case)| {
            let module = analysis
                .modules
                .iter()
                .find(|module| module.name == format!("parity_{index:03}"))
                .unwrap_or_else(|| panic!("wrapper module for {} was not elaborated", case.name));
            let actual = localparam(module.params.as_slice(), "x", &case.expression);
            let assigned = localparam(module.params.as_slice(), "y", &case.expression);
            ExpressionResult {
                expected: expected[index].clone(),
                actual,
                assigned,
                slang_actual: slang_results
                    .as_ref()
                    .map(|results| results[index].0.clone()),
                slang_assigned: slang_results
                    .as_ref()
                    .map(|results| results[index].1.clone()),
            }
        })
        .collect()
}

pub fn assert_expression_result(case: &ExpressionCase, result: &ExpressionResult) {
    let Value::Bits(expected) = &result.expected.value else {
        panic!("{} did not evaluate to bits", case.expression);
    };
    let expected_bits = expected
        .bits
        .iter()
        .map(|bit| match bit {
            Bit::B0 => false,
            Bit::B1 => true,
            _ => panic!("{} has unknown bits", case.expression),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        result.actual.bits.len(),
        expected.bits.len(),
        "inferred width for {}",
        case.expression
    );
    assert_eq!(
        result.actual.bits, expected_bits,
        "inferred value for {}",
        case.expression
    );
    assert_eq!(
        result.actual.signed, expected.signed,
        "inferred signedness for {}",
        case.expression
    );

    let assigned_width = expected
        .width()
        .checked_add(16)
        .expect("test width overflow") as usize;
    let extension = expected.signed && expected.bits.last() == Some(&Bit::B1);
    let mut assigned_bits = expected_bits.clone();
    assigned_bits.resize(assigned_width, extension);
    assert_eq!(
        result.assigned.bits.len(),
        assigned_width,
        "assignment-context width for {}",
        case.expression
    );
    assert_eq!(
        result.assigned.bits, assigned_bits,
        "assignment-context value for {}",
        case.expression
    );
    assert!(
        !result.assigned.signed,
        "explicitly unsigned assignment type for {}",
        case.expression
    );

    if let Some(actual) = &result.slang_actual {
        assert_eq!(
            actual.bits.len(),
            expected.bits.len(),
            "Slang inferred width for {}",
            case.expression
        );
        assert_eq!(
            actual.bits, expected_bits,
            "Slang inferred value for {}",
            case.expression
        );
        assert_eq!(
            actual.signed, expected.signed,
            "Slang inferred signedness for {}",
            case.expression
        );
    }
    if let Some(assigned) = &result.slang_assigned {
        let expected = &result.expected;
        let Value::Bits(expected) = &expected.value else {
            unreachable!();
        };
        let extension = expected.signed && expected.bits.last() == Some(&Bit::B1);
        let mut assigned_bits = expected_bits;
        assigned_bits.resize(assigned_width, extension);
        assert_eq!(
            assigned.bits.len(),
            assigned_width,
            "Slang assignment-context width for {}",
            case.expression
        );
        assert_eq!(
            assigned.bits, assigned_bits,
            "Slang assignment-context value for {}",
            case.expression
        );
        assert!(
            !assigned.signed,
            "Slang explicitly unsigned assignment type for {}",
            case.expression
        );
    }
}

pub fn assert_no_sv_errors(analysis: &SvAnalysis) {
    let errors = analysis
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == alchitry_diagnostics::Severity::Error)
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "SystemVerilog errors: {errors:#?}");
}

pub fn localparam(params: &[SvParam], name: &str, expression: &str) -> SvBits {
    params
        .iter()
        .find(|parameter| parameter.name == name)
        .unwrap_or_else(|| panic!("missing localparam {name} for {expression}"))
        .default
        .clone()
        .unwrap_or_else(|| panic!("localparam {name} was not evaluated: {expression}"))
}

fn slang_expression_results(
    files: &[lucid_sv::SvFile],
    wrappers: &str,
    count: usize,
) -> Option<Vec<(SvBits, SvBits)>> {
    static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
        "../../target/lucid_sv_parity_{}_{}.sv",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let source = files
        .iter()
        .map(|file| file.text.as_str())
        .chain(std::iter::once(wrappers))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, source).expect("write temporary Slang input");
    let output = match Command::new("slang")
        .arg("--ast-json")
        .arg("-")
        .arg("--ast-json-detailed-types")
        .arg(&path)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::remove_file(path).expect("remove temporary Slang input");
            eprintln!("slang is unavailable; skipping independent SV value checks");
            return None;
        }
        Err(error) => panic!("failed to run slang: {error}"),
    };
    fs::remove_file(path).expect("remove temporary Slang input");
    assert!(
        output.status.success(),
        "slang failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let json_start = stdout.find('{').expect("Slang AST JSON output");
    let json: JsonValue =
        serde_json::from_str(&stdout[json_start..]).expect("parse Slang AST JSON output");
    (0..count)
        .map(|index| {
            let name = format!("parity_{index:03}");
            let body = find_instance_body(&json["design"], &name)
                .unwrap_or_else(|| panic!("Slang has no elaborated body for {name}"));
            Some((slang_parameter(body, "x")?, slang_parameter(body, "y")?))
        })
        .collect()
}

fn find_instance_body<'a>(node: &'a JsonValue, name: &str) -> Option<&'a JsonValue> {
    if node["kind"] == "InstanceBody" && node["name"] == name {
        return Some(node);
    }
    match node {
        JsonValue::Array(items) => items.iter().find_map(|item| find_instance_body(item, name)),
        JsonValue::Object(items) => items
            .values()
            .find_map(|item| find_instance_body(item, name)),
        _ => None,
    }
}

fn slang_parameter(body: &JsonValue, name: &str) -> Option<SvBits> {
    let parameter = body["members"]
        .as_array()?
        .iter()
        .find(|member| member["name"] == name)?;
    let value = parameter["value"].as_str()?;
    Some(parse_sv_bits(value, &parameter["type"]))
}

fn parse_sv_bits(value: &str, ty: &JsonValue) -> SvBits {
    let type_width = json_type_width(ty);
    let type_signed = json_type_signed(ty);
    let (width, literal_signed, radix, digits, negative) =
        if let Some((width, value)) = value.split_once('\'') {
            let negative = width.starts_with('-');
            let width = width
                .trim_start_matches('-')
                .parse::<u32>()
                .unwrap_or(type_width);
            let value = value.trim_start_matches('s').trim_start_matches('S');
            let (radix, digits) = match value.chars().next().unwrap_or('d').to_ascii_lowercase() {
                'b' => (2, &value[1..]),
                'o' => (8, &value[1..]),
                'd' => (10, &value[1..]),
                'h' => (16, &value[1..]),
                _ => panic!("unknown Slang constant radix: {value}"),
            };
            (width, type_signed, radix, digits, negative)
        } else {
            (type_width, type_signed, 10, value, false)
        };
    let digits = digits.replace('_', "");
    assert!(
        !digits.is_empty()
            && !digits
                .chars()
                .any(|character| matches!(character, 'x' | 'X' | 'z' | 'Z'))
    );
    let integer = if let Some(digits) = digits.strip_prefix('-') {
        -BigInt::parse_bytes(digits.as_bytes(), radix).expect("Slang integer constant")
    } else {
        let integer =
            BigInt::parse_bytes(digits.as_bytes(), radix).expect("Slang integer constant");
        if negative { -integer } else { integer }
    };
    let bit_list = BitList::from_bigint(&integer, width, literal_signed);
    SvBits {
        bits: bit_list.bits.iter().map(|bit| *bit == Bit::B1).collect(),
        signed: type_signed,
    }
}

fn json_type_width(ty: &JsonValue) -> u32 {
    if let Some(range) = ty["range"].as_str()
        && let Some((left, right)) = range.trim_matches(['[', ']']).split_once(':')
    {
        let left = left.parse::<i64>().expect("SV range bound");
        let right = right.parse::<i64>().expect("SV range bound");
        return left.abs_diff(right) as u32 + 1;
    }
    if ty["kind"] == "IntegerType" {
        return 32;
    }
    1
}

fn json_type_signed(ty: &JsonValue) -> bool {
    ty["isSigned"]
        .as_bool()
        .or_else(|| ty["elementType"]["isSigned"].as_bool())
        .unwrap_or(false)
}
