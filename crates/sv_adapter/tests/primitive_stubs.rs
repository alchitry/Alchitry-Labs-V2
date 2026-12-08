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

fn assert_stub_interfaces_match_models(model_paths: &[std::path::PathBuf], stub_path: &Path) {
    let models = analyze_files(model_paths);
    let stubs = analyze_files(&[stub_path.to_owned()]);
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
    let mut models = Vec::new();
    collect_verilog(&primitives.join("unisims"), &mut models);
    assert_stub_interfaces_match_models(&models, &primitives.join("stubs.v"));
}

#[test]
fn generated_ice40_stubs_match_upstream_model_interfaces() {
    let primitives =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../alchitry_library/library/primitives/ice40");
    assert_stub_interfaces_match_models(
        &[primitives.join("cells_sim.v")],
        &primitives.join("stubs.v"),
    );
}
