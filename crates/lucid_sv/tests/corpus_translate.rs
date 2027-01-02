use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    ops::Range,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use alchitry_diagnostics::{FileId, Severity};
use alchitry_library::ComponentLibrary;
use alchitry_toolchain::{Profile, Tool, Toolchain};
use lucid_analysis::{
    AnalysisDatabase, Direction, ExternalModule, InstanceNode, ModuleInterface, ModuleRef,
    ParamInfo, PortInfo, Project, SourceFile, elaborate, global_scope, module_interface,
    module_types_in, parse_file, project_index,
    value::{Bit, BitList, Value, Width},
};
use lucid_sv::{TranslateOptions, Translation};
use sv_adapter::{
    SvAnalysis, SvBits, SvDirection, SvModule, SvOptions, SvSource, SvSymbolKey, SvType, analyze,
};

struct CorpusProject {
    db: AnalysisDatabase,
    project: Project,
    translation: Translation,
}

struct ElaborationParity<'a> {
    mapping: &'a [lucid_sv::ModuleName],
    sv_modules: &'a [SvModule],
    structs: &'a [lucid_analysis::value::StructType],
    checked: usize,
}

struct IndexedStubFile {
    path: PathBuf,
    text: String,
    preamble: Range<usize>,
    modules: HashMap<String, Range<usize>>,
}

struct CorpusStubs {
    primitives: Vec<IndexedStubFile>,
    vivado_ip_path: PathBuf,
    vivado_ip_text: String,
}

fn index_stub_file(path: PathBuf) -> IndexedStubFile {
    let text = fs::read_to_string(&path).unwrap();
    let mut preamble_end = 0usize;
    let mut saw_first_module = false;
    let mut current: Option<(String, usize)> = None;
    let mut modules = HashMap::new();
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if current.is_none() {
            if let Some(rest) = line.strip_prefix("module ") {
                let trimmed = rest.trim_start();
                let name_len = trimmed
                    .bytes()
                    .take_while(|byte| {
                        byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'$'
                    })
                    .count();
                if name_len > 0 {
                    if !saw_first_module {
                        preamble_end = line_start;
                        saw_first_module = true;
                    }
                    current = Some((trimmed[..name_len].to_owned(), line_start));
                }
            }
        } else if line.trim() == "endmodule"
            && let Some((name, start)) = current.take()
        {
            modules.insert(name, start..offset);
        }
    }

    IndexedStubFile {
        path,
        text,
        preamble: 0..preamble_end,
        modules,
    }
}

fn corpus_stubs(library_root: &Path) -> &'static CorpusStubs {
    static STUBS: OnceLock<CorpusStubs> = OnceLock::new();
    STUBS.get_or_init(|| {
        let vivado_ip_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../alchitry_project/test_data/externs/vivado_ip_stubs.sv");
        let vivado_ip_text = fs::read_to_string(&vivado_ip_path).unwrap();
        CorpusStubs {
            primitives: vec![
                index_stub_file(library_root.join("primitives/xilinx_7series/stubs.v")),
                index_stub_file(library_root.join("primitives/ice40/stubs.v")),
            ],
            vivado_ip_path,
            vivado_ip_text,
        }
    })
}

fn collect_referenced_primitive_names(
    lucids: &[PathBuf],
    sv_texts: &[(PathBuf, String)],
    stubs: &CorpusStubs,
) -> HashSet<String> {
    let is_primitive = |name: &str| {
        stubs
            .primitives
            .iter()
            .any(|stub| stub.modules.contains_key(name))
    };
    let mut names = HashSet::new();
    for path in lucids {
        let text = fs::read_to_string(path).unwrap();
        for instance in lucid_syntax::parse(&text)
            .syntax_node()
            .descendants()
            .filter_map(lucid_syntax::ast::ModuleInst::cast)
        {
            if let Some(name) = instance.module_name() {
                let text = name.text();
                if is_primitive(&text) {
                    names.insert(text);
                }
            }
        }
    }
    if !sv_texts.is_empty() {
        let sources: Vec<_> = sv_texts
            .iter()
            .enumerate()
            .map(|(index, (path, text))| SvSource {
                file: FileId(index as u32 + 1),
                path: path.clone(),
                text: text.clone(),
            })
            .collect();
        let analysis = analyze(
            &sources,
            &[],
            &SvOptions {
                lint: false,
                ..SvOptions::default()
            },
        );
        for occurrence in &analysis.occurrences {
            if let SvSymbolKey::Module(name) = &occurrence.key
                && is_primitive(name)
            {
                names.insert(name.clone());
            }
        }
    }
    names
}

fn sliced_stub_sources(
    stubs: &CorpusStubs,
    referenced: &HashSet<String>,
    first_id: u32,
) -> Vec<SvSource> {
    let mut sources = vec![SvSource {
        file: FileId(first_id),
        path: stubs.vivado_ip_path.clone(),
        text: stubs.vivado_ip_text.clone(),
    }];
    let mut next_id = first_id + 1;
    for stub in &stubs.primitives {
        let mut ranges: Vec<Range<usize>> = referenced
            .iter()
            .filter_map(|name| stub.modules.get(name).cloned())
            .collect();
        if ranges.is_empty() {
            continue;
        }
        ranges.sort_by_key(|range| range.start);
        let capacity = stub.preamble.len() + ranges.iter().map(|r| r.len() + 1).sum::<usize>();
        let mut snippet = String::with_capacity(capacity);
        snippet.push_str(&stub.text[stub.preamble.clone()]);
        for range in ranges {
            snippet.push('\n');
            snippet.push_str(&stub.text[range]);
        }
        sources.push(SvSource {
            file: FileId(next_id),
            path: stub.path.clone(),
            text: snippet,
        });
        next_id += 1;
    }
    sources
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

fn project_sources_with(
    lucids: &[PathBuf],
    sv_modules: &[SvModule],
    top: Option<String>,
    options: &TranslateOptions,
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
    let translation = lucid_sv::translate_with(&db, project, options);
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

fn project_sources(
    lucids: &[PathBuf],
    sv_modules: &[SvModule],
    top: Option<String>,
) -> CorpusProject {
    project_sources_with(lucids, sv_modules, top, &TranslateOptions::default())
}

fn interface_modules(
    lucids: &[PathBuf],
    systemverilog: &[PathBuf],
    library_root: &Path,
) -> (Vec<SvModule>, HashSet<String>) {
    let stubs = corpus_stubs(library_root);
    let sv_texts: Vec<_> = systemverilog
        .iter()
        .map(|path| (path.clone(), fs::read_to_string(path).unwrap()))
        .collect();
    let referenced = collect_referenced_primitive_names(lucids, &sv_texts, stubs);
    let mut sources: Vec<_> = sv_texts
        .into_iter()
        .enumerate()
        .map(|(index, (path, text))| SvSource {
            file: FileId(index as u32 + 1),
            path,
            text,
        })
        .collect();
    let next_id = sources.len() as u32 + 1;
    sources.extend(sliced_stub_sources(stubs, &referenced, next_id));
    let modules = analyze(
        &sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    )
    .modules;
    (modules, referenced)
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
                has_default: param.has_default,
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
                    SvDirection::InOut | SvDirection::Ref | SvDirection::Unspecified => {
                        Direction::InOut
                    }
                },
                signed: port.signed,
                width: if port.param_dependent {
                    unknown_width(&port.ty)
                } else {
                    concrete_width(&port.ty)
                },
                sv_dims: port.param_dependent.then(|| port.dims.clone()),
                sv_unpacked_dims: port.unpacked_ranges.clone(),
                sv_dims_default_only: port.dims_depend_on_local,
            })
            .collect(),
    }
}

fn concrete_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits { width, .. } | SvType::Struct { width, .. } => Width::Bits(*width),
        SvType::Array { size, element, .. } => {
            Width::Array(*size, Box::new(concrete_width(element)))
        }
        SvType::Unknown => Width::Unknown,
    }
}

fn unknown_width(ty: &SvType) -> Width {
    match ty {
        SvType::Bits { .. } | SvType::Struct { .. } | SvType::Unknown => Width::UnknownBits,
        SvType::Array { element, .. } => Width::UnknownArray(Box::new(unknown_width(element))),
    }
}

fn assert_sv_reanalyzes_without_errors(
    generated: Vec<(String, String)>,
    original_sv: &[PathBuf],
    library_root: &Path,
    referenced_primitives: &HashSet<String>,
) -> SvAnalysis {
    let stubs = corpus_stubs(library_root);
    let mut sources: Vec<_> = original_sv
        .iter()
        .enumerate()
        .map(|(index, path)| SvSource {
            file: FileId(index as u32 + 1),
            path: path.clone(),
            text: fs::read_to_string(path).unwrap(),
        })
        .collect();
    let stub_start = sources.len() as u32 + 1;
    let stub_sources = sliced_stub_sources(stubs, referenced_primitives, stub_start);
    let skip_ids: HashSet<FileId> = stub_sources.iter().map(|s| s.file).collect();
    sources.extend(stub_sources);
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

    let analysis = analyze(
        &sources,
        &[],
        &SvOptions {
            skip_diagnostics_files: skip_ids,
            ..SvOptions::default()
        },
    );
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
    let structs = index
        .globals
        .first()
        .map(|(_, global)| {
            global_scope(&corpus.db, corpus.project, *global)
                .structs
                .clone()
        })
        .unwrap_or_default();
    let mut parity = ElaborationParity {
        mapping: &corpus.translation.name_map.modules,
        sv_modules: &sv.modules,
        structs: &structs,
        checked: 0,
    };
    for root in &elaboration.root.children {
        check_instance_tree(
            &corpus.db,
            corpus.project,
            root,
            &index.modules,
            &mut parity,
        );
    }
    assert!(
        parity.checked > 0,
        "top elaboration contained no Lucid instances"
    );
}

fn check_instance_tree(
    db: &AnalysisDatabase,
    project: Project,
    node: &InstanceNode,
    modules: &[(String, ModuleRef<'_>)],
    parity: &mut ElaborationParity<'_>,
) {
    if let ModuleRef::Lucid(module_id) = node.module {
        let lucid_name = modules
            .iter()
            .find(|(_, module)| matches!(module, ModuleRef::Lucid(id) if *id == module_id))
            .map(|(name, _)| name)
            .expect("elaborated module exists in the project index");
        let sv_names: HashSet<&str> = parity
            .mapping
            .iter()
            .filter(|module| module.lucid_module == *lucid_name)
            .map(|module| module.sv_module.as_str())
            .collect();
        assert!(!sv_names.is_empty(), "no name-map entry for {lucid_name}");
        let types = module_types_in(db, project, module_id, node.env);
        let interface = module_interface(db, project, node.module, node.env);

        let source = module_id.file(db);
        let parsed = parse_file(db, source);
        let (is_hls, stats) = parsed
            .tree()
            .items()
            .find_map(|item| match item {
                lucid_syntax::ast::Item::Module(module)
                    if module.name().is_some_and(|name| name.text() == *lucid_name) =>
                {
                    let stats = module
                        .body()
                        .map(|body| body.stats().collect::<Vec<_>>())
                        .unwrap_or_default();
                    Some((false, stats))
                }
                lucid_syntax::ast::Item::HlsModule(module)
                    if module.name().is_some_and(|name| name.text() == *lucid_name) =>
                {
                    Some((true, Vec::new()))
                }
                _ => None,
            })
            .expect("Lucid module syntax exists");
        let expected_constants: Vec<(String, &BitList)> = stats
            .into_iter()
            .filter_map(|stat| match stat {
                lucid_syntax::ast::Stat::Const(constant) => Some(constant),
                _ => None,
            })
            .filter_map(|constant| {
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
                    .unwrap_or_else(|| {
                        panic!("no recorded const value for {name} at {}", node.path)
                    });
                bits_value(&expected.info).map(|bits| (name, bits))
            })
            .collect();

        let candidates: Vec<&SvModule> = parity
            .sv_modules
            .iter()
            .filter(|module| sv_names.contains(module.name.as_str()))
            .collect();
        let sv_module = candidates
            .iter()
            .copied()
            .find(|module| {
                let has_sv_params = module.params.iter().any(|param| !param.local);
                if has_sv_params {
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
                } else {
                    let ports_ok = interface.ports.iter().all(|port| {
                        module
                            .ports
                            .iter()
                            .find(|actual| actual.name == port.name)
                            .is_some_and(|actual| {
                                (is_hls || port.signed == actual.signed)
                                    && width_matches(&port.width, &actual.ty, parity.structs)
                            })
                    });
                    let consts_ok = expected_constants.iter().all(|(name, expected)| {
                        module
                            .params
                            .iter()
                            .find(|param| param.local && param.name == *name)
                            .and_then(|param| param.default.as_ref())
                            .is_some_and(|actual| bits_equal(expected, actual))
                    });
                    ports_ok && consts_ok
                }
            })
            .unwrap_or_else(|| panic!("no SV elaboration for {} ({lucid_name})", node.path));

        for port in &interface.ports {
            let actual = sv_module
                .ports
                .iter()
                .find(|actual| actual.name == port.name)
                .unwrap_or_else(|| panic!("missing {}.{} at {}", lucid_name, port.name, node.path));
            if !is_hls {
                assert_eq!(
                    port.signed, actual.signed,
                    "{}.{} signedness",
                    node.path, port.name
                );
            }
            assert!(
                width_matches(&port.width, &actual.ty, parity.structs),
                "{} port {}: Lucid={:?}, SystemVerilog={:?}",
                node.path,
                port.name,
                port.width,
                actual.ty
            );
        }

        for (name, expected) in &expected_constants {
            let actual = sv_module
                .params
                .iter()
                .find(|param| param.local && param.name == *name)
                .and_then(|param| param.default.as_ref())
                .unwrap_or_else(|| panic!("missing {lucid_name}.{name} at {}", node.path));
            assert!(
                bits_equal(expected, actual),
                "{} constant {name}: Lucid={expected:#?}, SystemVerilog={actual:#?}",
                node.path
            );
        }
        parity.checked += 1;
    }
    for child in &node.children {
        check_instance_tree(db, project, child, modules, parity);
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

fn width_matches(
    expected: &Width,
    actual: &SvType,
    structs: &[lucid_analysis::value::StructType],
) -> bool {
    match (expected, actual) {
        (Width::Bits(expected), SvType::Bits { width: actual, .. }) => expected == actual,
        (
            Width::Array(expected_size, expected_element),
            SvType::Array {
                size: actual_size,
                element: actual_element,
                ..
            },
        ) => {
            expected_size == actual_size && width_matches(expected_element, actual_element, structs)
        }
        (Width::Struct(_), SvType::Bits { .. } | SvType::Struct { .. }) => {
            type_width_bits(expected, structs) == sv_type_bits(actual)
        }
        (Width::Unknown | Width::UnknownBits | Width::UnknownArray(_), _) => true,
        (_, SvType::Unknown) => true,
        _ => type_width_bits(expected, structs) == sv_type_bits(actual),
    }
}

fn type_width_bits(width: &Width, structs: &[lucid_analysis::value::StructType]) -> Option<u32> {
    match width {
        Width::Bits(bits) => Some(*bits),
        Width::Array(length, element) => type_width_bits(element, structs)?.checked_mul(*length),
        Width::Struct(id) => structs
            .iter()
            .find(|structure| structure.id == *id)?
            .members
            .iter()
            .try_fold(0u32, |total, member| {
                total.checked_add(type_width_bits(&member.width, structs)?)
            }),
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}

fn sv_type_bits(ty: &SvType) -> Option<u32> {
    ty.bit_count()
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
    let (external_modules, referenced) = interface_modules(&lucids, &systemverilog, &library_root);
    let corpus = project_sources(&lucids, &external_modules, None);
    let generated = generated_sources(&corpus.translation);
    assert_sv_reanalyzes_without_errors(generated, &systemverilog, &library_root, &referenced);
}

struct ExampleProjectFiles {
    library_root: PathBuf,
    project_root: PathBuf,
    lucids: Vec<PathBuf>,
    systemverilog: Vec<PathBuf>,
}

fn collect_alp_sources(
    project_root: &Path,
    components_root: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let alp_path = fs::read_dir(project_root)
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "alp"))
        .unwrap_or_else(|| panic!("missing .alp file in {}", project_root.display()));
    let alp: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&alp_path).unwrap()).unwrap();
    let mut lucids = Vec::new();
    let mut systemverilog = Vec::new();
    let mut seen = HashSet::new();

    if let Some(entries) = alp
        .get("project")
        .and_then(|p| p.get("sourceFiles"))
        .and_then(|s| s.as_array())
    {
        for entry in entries {
            let Some(file) = entry.get("file") else {
                continue;
            };
            let Some(kind) = file.get("type").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(rel) = file.get("path").and_then(|v| v.as_str()) else {
                continue;
            };
            let resolved = match kind {
                "DiskFile" => project_root.join(rel),
                "Component" => components_root.join(rel),
                _ => continue,
            };
            if !seen.insert(resolved.clone()) {
                continue;
            }
            match resolved.extension().and_then(|ext| ext.to_str()) {
                Some("luc") => lucids.push(resolved),
                Some("v" | "sv") => systemverilog.push(resolved),
                _ => {}
            }
        }
    }
    lucids.sort();
    systemverilog.sort();
    (lucids, systemverilog)
}

fn collect_example_projects() -> Vec<ExampleProjectFiles> {
    let library_root =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library");
    let components = library_root.join("components");
    let projects_root = library_root.join("projects/Lucid");
    let mut projects: Vec<_> = fs::read_dir(&projects_root)
        .unwrap()
        .map(Result::unwrap)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    projects.sort();

    projects
        .into_iter()
        .map(|project_root| {
            let (lucids, systemverilog) = collect_alp_sources(&project_root, &components);
            ExampleProjectFiles {
                library_root: library_root.clone(),
                project_root,
                lucids,
                systemverilog,
            }
        })
        .collect()
}

fn run_parallel_examples<F: Fn(&ExampleProjectFiles) + Sync>(
    examples: &[ExampleProjectFiles],
    f: F,
) {
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .min(examples.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(example) = examples.get(idx) else {
                        break;
                    };
                    f(example);
                }
            });
        }
    });
}

#[test]
fn example_projects_translate_with_elaborated_parity() {
    let examples = collect_example_projects();
    run_parallel_examples(&examples, |example| {
        let (external_modules, referenced) = interface_modules(
            &example.lucids,
            &example.systemverilog,
            &example.library_root,
        );
        let corpus = project_sources(
            &example.lucids,
            &external_modules,
            Some("alchitry_top".to_owned()),
        );
        let generated = generated_sources(&corpus.translation);
        assert_slang_compiles(
            &example.project_root,
            &generated,
            &example.systemverilog,
            &example.library_root,
        );
        let sv = assert_sv_reanalyzes_without_errors(
            generated,
            &example.systemverilog,
            &example.library_root,
            &referenced,
        );
        assert_elaborated_parity(&corpus, &sv);
    });
}

#[test]
fn example_projects_translate_for_simulation_and_compile_with_icarus() {
    let icarus = available_icarus();
    let examples = collect_example_projects();
    let sim_options = TranslateOptions {
        simulation: true,
        ..Default::default()
    };
    run_parallel_examples(&examples, |example| {
        let (external_modules, referenced) = interface_modules(
            &example.lucids,
            &example.systemverilog,
            &example.library_root,
        );
        let corpus = project_sources_with(
            &example.lucids,
            &external_modules,
            Some("alchitry_top".to_owned()),
            &sim_options,
        );
        let generated = generated_sources(&corpus.translation);
        assert_sv_reanalyzes_without_errors(
            generated.clone(),
            &example.systemverilog,
            &example.library_root,
            &referenced,
        );
        if let Some(toolchain) = &icarus {
            assert_icarus_compiles(
                &example.project_root,
                &generated,
                &example.systemverilog,
                &example.lucids,
                &example.library_root,
                toolchain,
            );
        }
    });
}

fn slang_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("slang")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

/// Compiles the translated project with slang, when it is installed, as an independent check.
fn assert_slang_compiles(
    project_root: &Path,
    generated: &[(String, String)],
    original_sv: &[PathBuf],
    library_root: &Path,
) {
    if !slang_available() {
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

fn assert_icarus_compiles(
    project_root: &Path,
    generated: &[(String, String)],
    original_sv: &[PathBuf],
    lucids: &[PathBuf],
    library_root: &Path,
    toolchain: &Toolchain,
) {
    let output_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/icarus-corpus")
        .join(format!(
            "{}-{}",
            project_root.file_name().unwrap().to_string_lossy(),
            std::process::id()
        ));
    fs::create_dir_all(&output_root).unwrap();
    let mut sources = original_sv.to_vec();
    sources.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../alchitry_project/test_data/externs/vivado_ip_stubs.sv"),
    );
    for (index, (name, text)) in generated.iter().enumerate() {
        let path = output_root.join(format!("translated_{index}_{name}"));
        fs::write(&path, text).unwrap();
        sources.push(path);
    }
    let mut module_names = lucids
        .iter()
        .flat_map(|path| {
            let text = fs::read_to_string(path).unwrap();
            lucid_syntax::parse(&text)
                .syntax_node()
                .descendants()
                .filter_map(lucid_syntax::ast::ModuleInst::cast)
                .filter_map(|instance| instance.module_name().map(|name| name.text()))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let sv_sources = original_sv
        .iter()
        .enumerate()
        .map(|(index, path)| SvSource {
            file: FileId(index as u32 + 1),
            path: path.clone(),
            text: fs::read_to_string(path).unwrap(),
        })
        .collect::<Vec<_>>();
    let sv_analysis = analyze(&sv_sources, &[], &SvOptions::default());
    module_names.extend(sv_analysis.occurrences.iter().filter_map(|occurrence| {
        if occurrence.decl {
            return None;
        }
        match &occurrence.key {
            SvSymbolKey::Module(name) => Some(name.clone()),
            _ => None,
        }
    }));
    let mut has_glbl = false;
    for (index, (name, text)) in ComponentLibrary::default()
        .primitive_models(None, &module_names)
        .into_iter()
        .enumerate()
    {
        if name == "glbl.v" || name.ends_with("/glbl.v") {
            has_glbl = true;
        }
        let path = output_root.join(format!("primitive_{index}_{name}"));
        fs::write(&path, text).unwrap();
        sources.push(path);
    }

    let executable = output_root.join("compile.out");
    let mut command = toolchain.command(Tool::Iverilog);
    command
        .arg("-g2012")
        .arg("-i")
        .arg("-s")
        .arg("alchitry_top");
    if has_glbl {
        command.arg("-s").arg("glbl");
    }
    command
        .arg("-o")
        .arg(&executable)
        .arg("-I")
        .arg(library_root.join("primitives/xilinx_7series/unisims"));
    command.args(&sources);
    let result = command.output().expect("run Icarus compiler");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let stderr = String::from_utf8_lossy(&result.stderr);
    let errors = stdout
        .lines()
        .chain(stderr.lines())
        .filter(|line| {
            line.contains("error:")
                || line.contains("syntax error")
                || line.contains("Unable to bind")
        })
        .collect::<Vec<_>>();
    assert!(
        result.status.success(),
        "Icarus failed to compile {}:\n{}\n{}\ncommand sources: {sources:#?}",
        project_root.display(),
        errors.join("\n"),
        String::from_utf8_lossy(&result.stderr)
            .lines()
            .filter(|line| line.contains("warning:"))
            .take(20)
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let _ = fs::remove_dir_all(output_root);
}

fn available_icarus() -> Option<Toolchain> {
    match Toolchain::locate() {
        Ok(toolchain) if toolchain.has(Profile::Sim) => Some(toolchain),
        Ok(_) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("the installed toolchain is missing the simulation profile")
        }
        Ok(_) => None,
        Err(error) if std::env::var_os("ALCHITRY_REQUIRE_TOOLCHAIN").is_some() => {
            panic!("required toolchain is missing: {}", error.hint)
        }
        Err(_) => None,
    }
}

fn generated_sources(translation: &Translation) -> Vec<(String, String)> {
    translation
        .files
        .iter()
        .map(|file| (file.name.clone(), file.text.clone()))
        .collect()
}
