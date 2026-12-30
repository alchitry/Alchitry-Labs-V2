use std::{collections::BTreeMap, fs, path::Path};

use alchitry_diagnostics::FileId;
use sv_adapter::{SvAnalysis, SvOptions, SvSource, analyze};

fn collect_verilog(path: &Path, files: &mut Vec<std::path::PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(path)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for entry in entries {
        if entry.is_dir() {
            collect_verilog(&entry, files);
        } else if entry.extension().is_some_and(|extension| extension == "v") {
            files.push(entry);
        }
    }
}

fn analyze_files(paths: &[std::path::PathBuf]) -> SvAnalysis {
    let sources: Vec<_> = paths
        .iter()
        .enumerate()
        .map(|(index, path)| SvSource {
            file: FileId(index as u32 + 1),
            path: path.clone(),
            text: fs::read_to_string(path).unwrap(),
        })
        .collect();
    analyze(
        &sources,
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    )
}

fn slice_stub_modules(stub_path: &Path, names: &[&str]) -> String {
    let text = fs::read_to_string(stub_path).unwrap();
    let wanted: std::collections::HashSet<&str> = names.iter().copied().collect();
    let mut preamble_end = 0usize;
    let mut saw_first_module = false;
    let mut current: Option<(String, usize)> = None;
    let mut ranges = Vec::new();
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
            && wanted.contains(name.as_str())
        {
            ranges.push(start..offset);
        }
    }

    let mut out = String::from(&text[..preamble_end]);
    for range in ranges {
        out.push('\n');
        out.push_str(&text[range]);
    }
    out
}

fn assert_stub_modules_match_models(models: &SvAnalysis, stubs: &SvAnalysis) {
    assert!(
        !stubs
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == alchitry_diagnostics::Severity::Error),
        "generated stubs must analyze without errors: {:#?}",
        stubs.diagnostics
    );

    let model_modules: BTreeMap<_, _> = models
        .modules
        .iter()
        .map(|module| (module.name.as_str(), module))
        .collect();
    let stub_modules: BTreeMap<_, _> = stubs
        .modules
        .iter()
        .map(|module| (module.name.as_str(), module))
        .collect();

    assert_eq!(
        stub_modules.len(),
        stubs.modules.len(),
        "duplicate stub modules"
    );
    for (name, stub) in &stub_modules {
        let model = model_modules
            .get(name)
            .unwrap_or_else(|| panic!("generated stub `{name}` has no upstream model"));
        // Full model bodies may add implementation-only localparams that stubs omit.
        let stub_params: Vec<_> = stub
            .params
            .iter()
            .filter(|param| !param.local)
            .map(|param| (&param.name, param.local))
            .collect();
        let model_params: Vec<_> = model
            .params
            .iter()
            .filter(|param| !param.local)
            .map(|param| (&param.name, param.local))
            .collect();
        assert_eq!(
            stub_params, model_params,
            "parameter names differ in `{name}`"
        );

        let stub_ports: Vec<_> = stub
            .ports
            .iter()
            .map(|port| {
                (
                    &port.name,
                    port.direction,
                    port.signed,
                    &port.dims,
                    port.param_dependent,
                    (!port.param_dependent).then_some(&port.ty),
                )
            })
            .collect();
        let model_ports: Vec<_> = model
            .ports
            .iter()
            .map(|port| {
                (
                    &port.name,
                    port.direction,
                    port.signed,
                    &port.dims,
                    port.param_dependent,
                    (!port.param_dependent).then_some(&port.ty),
                )
            })
            .collect();
        assert_eq!(
            stub_ports, model_ports,
            "port interface differs in `{name}`"
        );
    }
    assert_eq!(
        stub_modules.len(),
        model_modules.len(),
        "missing or extra models"
    );
}

#[test]
fn generated_xilinx_stubs_match_upstream_model_interfaces() {
    let primitives = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_library/library/primitives/xilinx_7series");
    let sample = [
        "OBUFDS",
        "IBUFDS",
        "IOBUF",
        "OSERDESE2",
        "ISERDESE2",
        "ODDR",
        "IDDR",
        "MMCME2_BASE",
        "MMCME2_ADV",
        "PLLE2_BASE",
        "BUFG",
        "BUFR",
        "STARTUPE2",
        "BSCANE2",
        "DNA_PORT",
    ];
    let model_paths: Vec<_> = sample
        .iter()
        .map(|name| primitives.join("unisims").join(format!("{name}.v")))
        .collect();
    let models = analyze_files(&model_paths);
    let stub_path = primitives.join("stubs.v");
    let sliced = slice_stub_modules(&stub_path, &sample);
    let stubs = analyze(
        &[SvSource {
            file: FileId(1),
            path: stub_path,
            text: sliced,
        }],
        &[],
        &SvOptions {
            lint: false,
            ..SvOptions::default()
        },
    );
    assert_stub_modules_match_models(&models, &stubs);
}

#[test]
#[ignore = "exhaustive 251-file upstream unisim sweep; run with --ignored after regenerating stubs.v"]
fn generated_all_xilinx_stubs_match_upstream_model_interfaces() {
    let primitives = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../alchitry_library/library/primitives/xilinx_7series");
    let mut models = Vec::new();
    collect_verilog(&primitives.join("unisims"), &mut models);
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let chunk_size = models.len().div_ceil(workers).max(1);
    let mut combined_models = SvAnalysis::default();
    let chunks: Vec<_> = models.chunks(chunk_size).collect();
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|chunk| scope.spawn(move || analyze_files(chunk)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for partial in results {
        combined_models.modules.extend(partial.modules);
    }
    let stubs = analyze_files(&[primitives.join("stubs.v")]);
    assert_stub_modules_match_models(&combined_models, &stubs);
}

#[test]
fn generated_ice40_stubs_match_upstream_model_interfaces() {
    let primitives =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library/primitives/ice40");
    let models = analyze_files(&[primitives.join("cells_sim.v")]);
    let stubs = analyze_files(&[primitives.join("stubs.v")]);
    assert_stub_modules_match_models(&models, &stubs);
}
