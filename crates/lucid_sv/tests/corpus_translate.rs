use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use alchitry_diagnostics::{FileId, Severity};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, InstanceNode, ModuleInterface, ModuleRef,
    ParamInfo, PortInfo, Project, SourceFile, elaborate, module_interface, module_types_in,
    parse_file, project_index,
    value::{Bit, BitList, Value, Width},
};
use lucid_sv::Translation;
use sv_adapter::{SvAnalysis, SvBits, SvDirection, SvModule, SvOptions, SvSource, SvType, analyze};

struct CorpusProject {
    db: AnalysisDatabase,
    project: Project,
    translation: Translation,
}

fn collect_sources(root: &Path, output: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(root).unwrap().map(Result::unwrap).collect();
    entries.sort_by_key(|entry| entry.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_sources(&path, output);
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| matches!(extension, "luc" | "v" | "sv"))
        {
            output.push(path);
        }
    }
}

fn project_sources(
    lucids: &[PathBuf],
    sv_modules: &[SvModule],
    top: Option<String>,
) -> CorpusProject {
    let db = AnalysisDatabase::default();
    let sources = lucids
        .iter()
        .enumerate()
        .map(|(index, path)| {
            SourceFile::new(
                &db,
                FileId(index as u32 + 1),
                path.clone(),
                fs::read_to_string(path).unwrap(),
            )
        })
        .collect();
    let externals = sv_modules
        .iter()
        .map(|module| ExternalModule::new(&db, sv_interface(module), None))
        .collect();
    let project = Project::new(&db, sources, Vec::new(), externals, top);
    let translation = lucid_sv::translate(&db, project);
    let errors: Vec<_> = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "translator errors: {errors:#?}");
    CorpusProject {
        db,
        project,
        translation,
    }
}

fn interface_modules(systemverilog: &[PathBuf], library_root: &Path) -> Vec<SvModule> {
    let mut paths = systemverilog.to_vec();
    paths.extend([
        library_root.join("primitives/xilinx_7series/stubs.v"),
        library_root.join("primitives/ice40/stubs.v"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../alchitry_project/test_data/externs/vivado_ip_stubs.sv"),
    ]);
    let sources: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| SvSource {
            file: FileId(index as u32 + 1),
            path: path.clone(),
            text: fs::read_to_string(path).unwrap(),
        })
        .collect();
    analyze(&sources, &[], &SvOptions::default()).modules
}

fn sv_interface(module: &SvModule) -> ModuleInterface {
    ModuleInterface {
        name: module.name.clone(),
        params: module
            .params
            .iter()
            .filter(|param| !param.local)
            .map(|param| ParamInfo {
                name: param.name.clone(),
                default: param.default.as_ref().map(|value| {
                    Value::Bits(BitList::new(
                        value
                            .bits
                            .iter()
                            .map(|bit| if *bit { Bit::B1 } else { Bit::B0 })
                            .collect(),
                        value.signed,
                    ))
                }),
                has_constraint: false,
            })
            .collect(),
        ports: module
            .ports
            .iter()
            .map(|port| PortInfo {
                name: port.name.clone(),
                direction: match port.direction {
                    SvDirection::Input => Direction::Input,
                    SvDirection::Output => Direction::Output,
                    SvDirection::InOut => Direction::InOut,
                },
                signed: port.signed,
                width: if port.param_dependent {
                    unknown_width(&port.ty)
                } else {
                    concrete_width(&port.ty)
                },
                sv_dims: port.param_dependent.then(|| port.dims.clone()),
            })
            .collect(),
    }
}

fn concrete_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits(width) => Width::Bits(*width),
        SvType::Array(size, element) => Width::Array(*size, Box::new(concrete_width(element))),
        SvType::Unknown => Width::Unknown,
    }
}

fn unknown_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits(_) | SvType::Unknown => Width::UnknownBits,
        SvType::Array(_, element) => Width::UnknownArray(Box::new(unknown_width(element))),
    }
}

fn assert_sv_reanalyzes_without_errors(
    generated: Vec<(String, String)>,
    original_sv: &[PathBuf],
    library_root: &Path,
) -> SvAnalysis {
    let mut paths = original_sv.to_vec();
    paths.extend([
        library_root.join("primitives/xilinx_7series/stubs.v"),
        library_root.join("primitives/ice40/stubs.v"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../alchitry_project/test_data/externs/vivado_ip_stubs.sv"),
    ]);
    let mut sources: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| SvSource {
            file: FileId(index as u32 + 1),
            path: path.clone(),
            text: fs::read_to_string(path).unwrap(),
        })
        .collect();
    let generated_id_start = sources.len() as u32 + 1;
    sources.extend(
        generated
            .into_iter()
            .enumerate()
            .map(|(index, (name, text))| SvSource {
                file: FileId(generated_id_start + index as u32),
                path: PathBuf::from(format!("translated/{name}")),
                text,
            }),
    );

    let analysis = analyze(&sources, &[], &SvOptions::default());
    let errors: Vec<_> = analysis
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    let paths: HashMap<_, _> = sources
        .iter()
        .map(|source| {
            (
                source.file,
                (source.path.display().to_string(), &source.text),
            )
        })
        .collect();
    let mut summary = BTreeMap::new();
    for diagnostic in &errors {
        let (path, text) = paths
            .get(&diagnostic.file)
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .unwrap_or(("<unknown file>", ""));
        let start = u32::from(diagnostic.range.start()) as usize;
        let before = text.get(..start.min(text.len())).unwrap_or_default();
        let line_number = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
        let source_line = text.lines().nth(line_number - 1).unwrap_or_default().trim();
        let context = text
            .lines()
            .skip(line_number.saturating_sub(3))
            .take(5)
            .collect::<Vec<_>>()
            .join("\n");
        *summary
            .entry((
                path.to_owned(),
                line_number,
                source_line.to_owned(),
                context,
                diagnostic.code.to_owned(),
                diagnostic.message.clone(),
            ))
            .or_insert(0usize) += 1;
    }
    assert!(
        errors.is_empty(),
        "{} SV errors:\n{:#?}",
        errors.len(),
        summary
    );
    analysis
}

fn assert_elaborated_parity(corpus: &CorpusProject, sv: &SvAnalysis) {
    let Some(elaboration) = elaborate(&corpus.db, corpus.project) else {
        return;
    };
    let index = project_index(&corpus.db, corpus.project);
    let mapping = &corpus.translation.name_map.modules;
    let mut checked = 0;
    for root in &elaboration.root.children {
        check_instance_tree(
            &corpus.db,
            corpus.project,
            root,
            &index.modules,
            mapping,
            &sv.modules,
            &mut checked,
        );
    }
    assert!(checked > 0, "top elaboration contained no Lucid instances");
}

fn check_instance_tree(
    db: &AnalysisDatabase,
    project: Project,
    node: &InstanceNode,
    modules: &[(String, ModuleRef<'_>)],
    mapping: &[lucid_sv::ModuleName],
    sv_modules: &[SvModule],
    checked: &mut usize,
) {
    if let ModuleRef::Lucid(module_id) = node.module {
        let lucid_name = modules
            .iter()
            .find(|(_, module)| matches!(module, ModuleRef::Lucid(id) if *id == module_id))
            .map(|(name, _)| name)
            .expect("elaborated module exists in the project index");
        let sv_name = mapping
            .iter()
            .find(|module| module.lucid_module == *lucid_name)
            .map(|module| module.sv_module.as_str())
            .unwrap_or_else(|| panic!("no name-map entry for {lucid_name}"));
        let types = module_types_in(db, project, module_id, node.env);
        let sv_module = sv_modules
            .iter()
            .filter(|module| module.name == sv_name)
            .find(|module| {
                types.params.iter().all(|(name, value)| {
                    let Some(expected) = bits_value(value) else {
                        return true;
                    };
                    module
                        .params
                        .iter()
                        .find(|param| !param.local && param.name == *name)
                        .and_then(|param| param.default.as_ref())
                        .is_some_and(|actual| bits_equal(expected, actual))
                })
            })
            .unwrap_or_else(|| panic!("no SV elaboration for {} ({lucid_name})", node.path));
        let interface = module_interface(db, project, node.module, node.env);
        for port in &interface.ports {
            let actual = sv_module
                .ports
                .iter()
                .find(|actual| actual.name == port.name)
                .unwrap_or_else(|| panic!("missing {}.{} at {}", lucid_name, port.name, node.path));
            assert_eq!(
                port.signed, actual.signed,
                "{}.{} signedness",
                node.path, port.name
            );
            assert!(
                width_matches(&port.width, &actual.ty),
                "{} port {}: Lucid={:?}, SystemVerilog={:?}",
                node.path,
                port.name,
                port.width,
                actual.ty
            );
        }

        let source = module_id.file(db);
        let parsed = parse_file(db, source);
        let ast_module = parsed
            .tree()
            .items()
            .find_map(|item| match item {
                lucid_syntax::ast::Item::Module(module)
                    if module.name().is_some_and(|name| name.text() == *lucid_name) =>
                {
                    Some(module)
                }
                _ => None,
            })
            .expect("Lucid module syntax exists");
        let stats = ast_module
            .body()
            .map(|body| body.stats().collect::<Vec<_>>())
            .unwrap_or_default();
        for constant in stats.into_iter().filter_map(|stat| match stat {
            lucid_syntax::ast::Stat::Const(constant) => Some(constant),
            _ => None,
        }) {
            let name = constant.name().unwrap().text();
            let expression = constant.value().unwrap();
            let range = expression.syntax().text_range();
            let Some(expected) = types.expressions.iter().find(|expression| {
                expression.start == u32::from(range.start())
                    && expression.end == u32::from(range.end())
            }) else {
                panic!("no recorded const value for {name} at {}", node.path);
            };
            let Some(expected) = bits_value(&expected.info) else {
                continue;
            };
            let actual = sv_module
                .params
                .iter()
                .find(|param| param.local && param.name == name)
                .and_then(|param| param.default.as_ref())
                .unwrap_or_else(|| panic!("missing {lucid_name}.{name} at {}", node.path));
            assert!(
                bits_equal(expected, actual),
                "{} constant {name}: Lucid={expected:#?}, SystemVerilog={actual:#?}",
                node.path
            );
        }
        *checked += 1;
    }
    for child in &node.children {
        check_instance_tree(db, project, child, modules, mapping, sv_modules, checked);
    }
}

fn bits_value(value: &lucid_analysis::value::ExprInfo) -> Option<&BitList> {
    let Value::Bits(bits) = &value.value else {
        return None;
    };
    bits.bits
        .iter()
        .all(|bit| matches!(bit, Bit::B0 | Bit::B1))
        .then_some(bits)
}

fn bits_equal(expected: &BitList, actual: &SvBits) -> bool {
    expected.signed == actual.signed
        && expected.bits.len() == actual.bits.len()
        && expected
            .bits
            .iter()
            .zip(&actual.bits)
            .all(|(expected, actual)| {
                matches!((expected, actual), (Bit::B0, false) | (Bit::B1, true))
            })
}

fn width_matches(expected: &Width, actual: &SvType) -> bool {
    match (expected, actual) {
        (Width::Bits(expected), SvType::Bits(actual)) => expected == actual,
        (
            Width::Array(expected_size, expected_element),
            SvType::Array(actual_size, actual_element),
        ) => expected_size == actual_size && width_matches(expected_element, actual_element),
        (Width::Struct(_), SvType::Bits(_)) => true,
        (Width::Unknown | Width::UnknownBits | Width::UnknownArray(_), _) => true,
        (_, SvType::Unknown) => true,
        _ => false,
    }
}

#[test]
fn component_library_translates_and_reanalyzes_without_errors() {
    let library_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library");
    let components = library_root.join("components");
    let mut component_files = Vec::new();
    collect_sources(&components, &mut component_files);
    let lucids: Vec<_> = component_files
        .iter()
        .filter(|path| path.extension().is_some_and(|extension| extension == "luc"))
        .cloned()
        .collect();
    let systemverilog: Vec<_> = component_files
        .iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| matches!(extension.to_str(), Some("v" | "sv")))
        })
        .cloned()
        .collect();
    let external_modules = interface_modules(&systemverilog, &library_root);
    let corpus = project_sources(&lucids, &external_modules, None);
    let generated = generated_sources(&corpus.translation);
    assert_sv_reanalyzes_without_errors(generated, &systemverilog, &library_root);
}

#[test]
fn every_example_project_translates_and_reanalyzes_without_errors() {
    let library_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library");
    let components = library_root.join("components");
    let mut component_files = Vec::new();
    collect_sources(&components, &mut component_files);
    let component_names: HashSet<_> = component_files
        .iter()
        .filter_map(|path| path.file_name().map(|name| name.to_os_string()))
        .collect();
    let projects_root = library_root.join("projects/Lucid");
    let mut projects: Vec<_> = fs::read_dir(&projects_root)
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    projects.sort();

    for project_root in projects {
        let source_root = project_root.join("source");
        let mut project_files = Vec::new();
        collect_sources(&source_root, &mut project_files);
        let mut lucids = Vec::new();
        let mut systemverilog = Vec::new();
        for path in project_files {
            let Some(name) = path.file_name() else {
                continue;
            };
            if component_names.contains(name) {
                continue;
            }
            match path.extension().and_then(|extension| extension.to_str()) {
                Some("luc") => lucids.push(path),
                Some("v" | "sv") => systemverilog.push(path),
                _ => {}
            }
        }
        for path in &component_files {
            match path.extension().and_then(|extension| extension.to_str()) {
                Some("luc") => lucids.push(path.clone()),
                Some("v" | "sv") => systemverilog.push(path.clone()),
                _ => {}
            }
        }
        lucids.sort();
        systemverilog.sort();
        let external_modules = interface_modules(&systemverilog, &library_root);
        let corpus = project_sources(&lucids, &external_modules, Some("alchitry_top".to_owned()));
        let generated = generated_sources(&corpus.translation);
        assert_slang_compiles(&project_root, &generated, &systemverilog, &library_root);
        let sv = assert_sv_reanalyzes_without_errors(generated, &systemverilog, &library_root);
        assert_elaborated_parity(&corpus, &sv);
    }
}

/// Compiles the translated project with slang, when it is installed, as an independent check.
fn assert_slang_compiles(
    project_root: &Path,
    generated: &[(String, String)],
    original_sv: &[PathBuf],
    library_root: &Path,
) {
    let Ok(version) = std::process::Command::new("slang")
        .arg("--version")
        .output()
    else {
        eprintln!("slang is not installed; skipping the slang compile check");
        return;
    };
    if !version.status.success() {
        return;
    }
    let project = project_root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .replace(' ', "_");
    let directory = std::env::temp_dir()
        .join(format!("lucid_sv_slang_{}", std::process::id()))
        .join(project);
    fs::create_dir_all(&directory).unwrap();
    let mut files = Vec::new();
    for (name, text) in generated {
        let path = directory.join(name);
        fs::write(&path, text).unwrap();
        files.push(path);
    }
    files.extend(original_sv.iter().cloned());
    files.extend([
        library_root.join("primitives/xilinx_7series/stubs.v"),
        library_root.join("primitives/ice40/stubs.v"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../alchitry_project/test_data/externs/vivado_ip_stubs.sv"),
    ]);
    let output = std::process::Command::new("slang")
        .args(["-q", "--timescale", "1ns/1ps", "--top", "alchitry_top"])
        .args(&files)
        .output()
        .unwrap();
    let messages = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let errors: Vec<_> = messages
        .lines()
        .filter(|line| line.contains("error:"))
        .collect();
    assert!(
        output.status.success() && errors.is_empty(),
        "slang rejected {}:\n{}",
        project_root.display(),
        errors.join("\n")
    );
    let _ = fs::remove_dir_all(&directory);
}

fn generated_sources(translation: &Translation) -> Vec<(String, String)> {
    translation
        .files
        .iter()
        .map(|file| (file.name.clone(), file.text.clone()))
        .collect()
}
