use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use alchitry_boards::FpgaFamily;
use alchitry_constraints::{to_pcf, to_sdc, to_xdc};
use alchitry_diagnostics::Severity;
use alchitry_project::{CONSTRAINT_DIR, CORES_DIR, Language, SOURCE_DIR, Workspace};

use crate::{BuildError, PreparedBuild, StageTarget, StagedSources, scripts};

fn reset_directory(directory: &Path) -> Result<(), std::io::Error> {
    if directory.exists() {
        fs::remove_dir_all(directory)?;
    }
    fs::create_dir_all(directory)
}

pub(crate) fn prepare(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
) -> Result<PreparedBuild, BuildError> {
    let started_at = SystemTime::now();
    let directory = std::path::absolute(directory.as_ref())?;
    let staged = stage_sources(workspace, &directory, StageTarget::Build)?;
    let inputs = workspace.build_inputs();
    let board = inputs.board.ok_or(BuildError::MissingBoard)?;
    let top = inputs.top.clone().ok_or(BuildError::MissingTop)?;
    let top_ports = workspace
        .top_ports()
        .ok_or_else(|| BuildError::InvalidTop(top.clone()))?;
    let translation = staged.translation;
    let sv_top = translation
        .name_map
        .modules
        .iter()
        .find(|module| module.lucid_module == top)
        .map(|module| module.sv_module.clone())
        .unwrap_or_else(|| top.clone());
    let source_directory = staged.source_directory;
    let constraint_directory = directory.join(CONSTRAINT_DIR);
    reset_directory(&constraint_directory)?;
    let mut source_list = staged.sources;

    let mut xci_files = Vec::new();
    let cores_directory = directory.join(CORES_DIR);
    if cores_directory.exists() {
        fs::remove_dir_all(&cores_directory)?;
    }
    for core in &inputs.ip_cores {
        xci_files.extend(stage_ip_core(core, &cores_directory)?);
    }

    let constraint_set = workspace.constraint_set();
    if board.family() == FpgaFamily::Artix7 {
        fs::write(
            constraint_directory.join("alchitry.xdc"),
            to_xdc(&constraint_set, &top_ports, board.spi_bus_width()),
        )?;
    } else {
        fs::write(
            constraint_directory.join("alchitry.pcf"),
            to_pcf(&constraint_set, &top_ports),
        )?;
        fs::write(
            constraint_directory.join("alchitry.sdc"),
            to_sdc(&constraint_set, &top_ports),
        )?;
    }
    for file in &inputs.constraint_files {
        if let Language::NativeConstraint(format) = file.language {
            if !format.supports_family(board.family()) {
                continue;
            }
            let extension = file
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_else(|| format.extension());
            fs::write(
                constraint_directory.join(staged_name(file.id.0, &file.path, extension)),
                &file.text,
            )?;
        }
    }
    source_list.sort();
    xci_files.sort();
    let script = if board.family() == FpgaFamily::Artix7 {
        let script = directory.join("project.tcl");
        fs::write(
            &script,
            scripts::vivado_script(
                board,
                &sv_top,
                &source_directory,
                &constraint_directory,
                &xci_files,
            ),
        )?;
        script
    } else {
        let project = directory.join("alchitry_syn.prj");
        fs::write(
            &project,
            scripts::icecube_project(board, &sv_top, &source_list, &constraint_directory),
        )?;
        project
    };
    Ok(PreparedBuild {
        directory,
        source_directory,
        constraint_directory,
        board,
        top,
        sv_top,
        script,
        translation,
        started_at,
    })
}

pub fn stage_sources(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    target: StageTarget,
) -> Result<StagedSources, BuildError> {
    let simulation = target == StageTarget::Simulation;
    if simulation {
        let inouts = workspace
            .top_inout_ports()
            .into_iter()
            .map(|name| format!("top-level inout port '{name}' is not supported"))
            .collect::<Vec<_>>();
        if !inouts.is_empty() {
            return Err(BuildError::Unsupported(inouts));
        }
    }

    let diagnostics = workspace.diagnostics();
    let errors = diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(BuildError::Diagnostics(errors));
    }

    let inputs = workspace.build_inputs();
    let options = lucid_sv::TranslateOptions { simulation };
    let translation = workspace.translate_with(&options);
    let errors = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .cloned()
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(BuildError::Translation(errors));
    }

    let directory = directory.as_ref();
    let source_directory = directory.join(SOURCE_DIR);
    reset_directory(&source_directory)?;
    let mut sources = Vec::new();
    for file in &inputs.source_files {
        if file.language == Language::Lucid {
            continue;
        }
        let extension = file
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("sv");
        let destination = source_directory.join(staged_name(file.id.0, &file.path, extension));
        fs::write(&destination, &file.text)?;
        sources.push(destination);
    }

    let mut extra_toplevels = Vec::new();
    if simulation {
        let instances = workspace.instantiated_modules();
        let instantiated = instances
            .iter()
            .map(|(name, _, _)| name.clone())
            .collect::<HashSet<_>>();
        let mut unsupported = instances
            .iter()
            .filter(|(name, _, _)| unsupported_clock_primitive(name))
            .map(|(name, _, _)| format!("clock-generation primitive '{name}'"))
            .collect::<Vec<_>>();

        for (index, core) in inputs.ip_cores.iter().enumerate() {
            let module_names = core
                .stub
                .map(|stub| workspace.sv_module_names(stub))
                .unwrap_or_default();
            let is_instantiated = instantiated.contains(&core.name)
                || module_names.iter().any(|name| instantiated.contains(name));
            if !is_instantiated {
                continue;
            }
            let is_unsupported_ip = core.name.starts_with("clk_wiz")
                || core.name.starts_with("mig_")
                || module_names
                    .iter()
                    .any(|name| name.starts_with("clk_wiz") || name.starts_with("mig_"));
            if is_unsupported_ip {
                unsupported.push(format!(
                    "IP core '{}' does not have a supported simulation model",
                    core.name
                ));
                continue;
            }
            if core.sim_sources.is_empty() {
                unsupported.push(format!(
                    "instantiated IP core '{}' has no simulation netlist",
                    core.name
                ));
                continue;
            }
            for (source_index, source) in core.sim_sources.iter().enumerate() {
                let extension = source
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("v");
                let id = (index as u32 + 1) * 100_000 + source_index as u32;
                let destination = source_directory.join(staged_name(id, source, extension));
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(source, &destination)?;
                sources.push(destination);
            }
        }

        if !unsupported.is_empty() {
            unsupported.sort();
            unsupported.dedup();
            return Err(BuildError::Unsupported(unsupported));
        }

        for (index, (file_name, text)) in workspace
            .primitive_models(
                &instances
                    .iter()
                    .map(|(name, _, _)| name.clone())
                    .collect::<Vec<_>>(),
            )
            .into_iter()
            .enumerate()
        {
            let path = PathBuf::from(&file_name);
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("v");
            let destination =
                source_directory.join(staged_name(900_000 + index as u32, &path, extension));
            fs::write(&destination, text)?;
            if file_name == "glbl.v" {
                extra_toplevels.push("glbl".to_owned());
            }
            sources.push(destination);
        }
    }

    for generated in &translation.files {
        let destination = source_directory.join(&generated.name);
        fs::write(&destination, &generated.text)?;
        sources.push(destination);
    }
    let name_map = translation
        .name_map_json()
        .map_err(|error| BuildError::Io(std::io::Error::other(error.to_string())))?;
    fs::write(source_directory.join("name_map.json"), name_map)?;

    Ok(StagedSources {
        source_directory,
        sources,
        extra_toplevels,
        translation,
    })
}

/// Copies an IP core into `<build>/cores/<name>/` and returns the staged `.xci`.
///
/// Vivado keeps an IP's output products (synthesis checkpoint, stub, XDC,
/// MIG `.prj`, ...) next to its `.xci`, so the whole core directory is copied.
/// This lets `generate_target`/`synth_ip` reuse up-to-date products and lets
/// `upgrade_ip` modify the copy instead of the user's project files.
fn stage_ip_core(
    core: &alchitry_project::IpCoreInfo,
    cores_directory: &Path,
) -> Result<Option<PathBuf>, BuildError> {
    let Some(xci) = &core.xci else {
        return Ok(None);
    };
    let core_name = sanitized_core_name(&core.name);
    let destination_directory = cores_directory.join(&core_name);
    fs::create_dir_all(&destination_directory)?;
    let xci_name = xci.file_name().unwrap_or_default();
    let source_directory = xci.parent().filter(|parent| {
        // Only copy whole directories laid out the way Vivado creates them
        // (`<dir>/<module>/<module>.xci`); never copy e.g. the project root.
        parent.file_name() == xci.file_stem() || parent.file_name() == Some(core.name.as_ref())
    });
    if let Some(source_directory) = source_directory {
        copy_directory(source_directory, &destination_directory)?;
    } else {
        for file in core.files.iter().chain(std::iter::once(xci)) {
            if file.is_file()
                && let Some(name) = file.file_name()
            {
                fs::copy(file, destination_directory.join(name))?;
            }
        }
    }
    let staged = destination_directory.join(xci_name);
    if !staged.is_file() {
        fs::copy(xci, &staged)?;
    }
    stage_xci_references(xci, &staged, cores_directory)?;
    Ok(Some(staged))
}

fn stage_xci_references(
    source_xci: &Path,
    staged_xci: &Path,
    cores_directory: &Path,
) -> Result<(), BuildError> {
    let source_text = fs::read_to_string(source_xci)?;
    let references = xci_file_references(&source_text);
    if references.is_empty() {
        return Ok(());
    }

    let Some(source_directory) = source_xci.parent() else {
        return Ok(());
    };
    let Some(staged_directory) = staged_xci.parent() else {
        return Ok(());
    };
    let cores_directory = normalize_path(cores_directory);
    let mut staged_text = fs::read_to_string(staged_xci)?;
    let mut changed = false;

    for reference in references {
        if is_absolute_reference(&reference) {
            continue;
        }

        let source = resolve_relative_reference(source_directory, &reference);
        let destination = resolve_relative_reference(staged_directory, &reference);
        if destination.starts_with(&cores_directory) {
            if source.is_file() {
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                }
                fs::copy(source, destination)?;
            }
        } else {
            let absolute_source = if source.is_absolute() {
                source
            } else {
                std::path::absolute(source)?
            };
            let absolute_source = normalize_path(&absolute_source);
            let replacement = absolute_source.to_string_lossy();
            let rewritten = replace_xci_reference(&staged_text, &reference, &replacement);
            changed |= rewritten != staged_text;
            staged_text = rewritten;
        }
    }

    if changed {
        fs::write(staged_xci, staged_text)?;
    }
    Ok(())
}

pub(crate) fn xci_file_references(text: &str) -> Vec<String> {
    let mut references = Vec::new();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(text) {
        collect_json_xci_references(&value, &mut references);
    } else {
        let mut cursor = 0;
        while let Some(index) = text[cursor..].find("XML_INPUT_FILE") {
            let start = cursor + index;
            let Some(open_end) = text[start..].find('>') else {
                break;
            };
            let value_start = start + open_end + 1;
            let Some(value_end) = text[value_start..].find('<') else {
                break;
            };
            let value = text[value_start..value_start + value_end].trim();
            if !value.is_empty() {
                references.push(value.to_owned());
            }
            cursor = value_start + value_end + 1;
        }
    }

    let mut seen = HashSet::new();
    references.retain(|reference| seen.insert(reference.clone()));
    references
}

fn collect_json_xci_references(value: &serde_json::Value, references: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, value) in object {
                if key == "XML_INPUT_FILE" {
                    collect_json_reference_values(value, references);
                } else {
                    collect_json_xci_references(value, references);
                }
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_json_xci_references(value, references);
            }
        }
        _ => {}
    }
}

fn collect_json_reference_values(value: &serde_json::Value, references: &mut Vec<String>) {
    match value {
        serde_json::Value::String(value) if !value.is_empty() => references.push(value.clone()),
        serde_json::Value::Array(values) => {
            for value in values {
                collect_json_reference_values(value, references);
            }
        }
        serde_json::Value::Object(object) => {
            if let Some(value) = object.get("value") {
                collect_json_reference_values(value, references);
            }
        }
        _ => {}
    }
}

fn replace_xci_reference(text: &str, old: &str, new: &str) -> String {
    if serde_json::from_str::<serde_json::Value>(text).is_ok()
        && let (Ok(old), Ok(new)) = (serde_json::to_string(old), serde_json::to_string(new))
    {
        text.replace(&old, &new)
    } else {
        text.replace(old, &escape_xml_text(new))
    }
}

fn escape_xml_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) fn is_absolute_reference(reference: &str) -> bool {
    let bytes = reference.as_bytes();
    Path::new(reference).is_absolute()
        || reference.starts_with('/')
        || reference.starts_with('\\')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

pub(crate) fn resolve_relative_reference(directory: &Path, reference: &str) -> PathBuf {
    let mut path = directory.to_path_buf();
    for component in reference.split(['/', '\\']) {
        if !component.is_empty() {
            path.push(component);
        }
    }
    normalize_path(&path)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {
                normalized.push(component.as_os_str());
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                } else if !normalized.has_root() {
                    normalized.push(component.as_os_str());
                }
            }
            std::path::Component::Normal(_) => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

fn sanitized_core_name(name: &str) -> String {
    let name = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if name.is_empty() {
        "ip_core".to_owned()
    } else {
        name
    }
}

fn copy_directory(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(".Xil" | "managed_ip_project" | "ip_user_files")
        ) {
            continue;
        }
        let path = entry.path();
        let target = destination.join(&name);
        if entry.file_type()?.is_dir() {
            copy_directory(&path, &target)?;
        } else if path.is_file() {
            fs::copy(&path, &target)?;
        }
    }
    Ok(())
}

fn unsupported_clock_primitive(name: &str) -> bool {
    matches!(
        name,
        "PLLE2_BASE"
            | "PLLE2_ADV"
            | "MMCME2_BASE"
            | "MMCME2_ADV"
            | "SB_PLL40_CORE"
            | "SB_PLL40_PAD"
            | "SB_PLL40_2F_CORE"
            | "SB_PLL40_2_PAD"
    )
}

fn staged_name(id: u32, path: &Path, fallback_extension: &str) -> String {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("source");
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or(fallback_extension);
    let safe_stem = stem
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    format!("{id}_{safe_stem}.{extension}")
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;
    use alchitry_project::{FileRole, Workspace};

    use super::{
        prepare, resolve_relative_reference, stage_ip_core, stage_sources, stage_xci_references,
        xci_file_references,
    };
    use crate::{BuildError, StageTarget};

    #[test]
    fn prepare_stages_translated_sources_constraints_and_name_map() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Au));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-stage-test-{}", std::process::id()));

        let prepared = prepare(&mut workspace, &directory).unwrap();

        assert_eq!(prepared.sv_top, "top");
        assert!(prepared.source_directory.join("top.sv").is_file());
        assert!(prepared.source_directory.join("name_map.json").is_file());
        let xdc_path = prepared.constraint_directory.join("alchitry.xdc");
        assert!(xdc_path.is_file());
        // The Vivado build relies on the bitstream and configuration
        // properties Alchitry Labs applied, so they must be in the XDC.
        let xdc = std::fs::read_to_string(xdc_path).unwrap();
        assert!(
            xdc.contains("set_property BITSTREAM.GENERAL.COMPRESS TRUE [current_design]"),
            "{xdc}"
        );
        // The SPI bus width follows the selected board (the Au uses 2).
        assert!(
            xdc.contains("set_property BITSTREAM.CONFIG.SPI_BUSWIDTH 2 [current_design]"),
            "{xdc}"
        );
        assert!(prepared.script.is_file());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn icecube_staging_writes_the_synthesis_project_without_a_tcl_flow_script() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Cu));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-icecube-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);

        let prepared = prepare(&mut workspace, &directory).unwrap();

        assert_eq!(prepared.script, directory.join("alchitry_syn.prj"));
        assert!(prepared.script.is_file());
        assert!(!directory.join("iCEcube2_flow.tcl").exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn prepare_removes_stale_sources_and_constraints() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Cu));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-stage-stale-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(directory.join("source")).unwrap();
        std::fs::create_dir_all(directory.join("constraint")).unwrap();
        std::fs::write(directory.join("source/old.v"), "module old; endmodule\n").unwrap();
        std::fs::write(
            directory.join("constraint/merged_constraints.pcf"),
            "set_io old 1\n",
        )
        .unwrap();

        let prepared = prepare(&mut workspace, &directory).unwrap();

        assert!(!prepared.source_directory.join("old.v").exists());
        assert!(prepared.source_directory.join("top.sv").is_file());
        assert!(prepared.source_directory.join("name_map.json").is_file());
        assert!(
            !prepared
                .constraint_directory
                .join("merged_constraints.pcf")
                .exists()
        );
        assert!(prepared.constraint_directory.join("alchitry.pcf").is_file());
        assert!(prepared.constraint_directory.join("alchitry.sdc").is_file());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn prepare_stages_whole_ip_core_directories_and_reads_them_in_the_vivado_script() {
        use alchitry_library::ComponentLibrary;

        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-ip-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project_root);
        let core_directory = project_root.join("cores").join("clk_wiz_0");
        std::fs::create_dir_all(core_directory.join("doc")).unwrap();
        std::fs::create_dir_all(project_root.join("cores").join("managed_ip_project")).unwrap();
        std::fs::write(
            core_directory.join("clk_wiz_0.xci"),
            r#"{"vlnv":"xilinx.com:ip:clk_wiz:6.0"}"#,
        )
        .unwrap();
        std::fs::write(core_directory.join("clk_wiz_0.dcp"), "checkpoint").unwrap();
        std::fs::write(core_directory.join("clk_wiz_0.xdc"), "# ip constraints\n").unwrap();
        std::fs::write(core_directory.join("doc").join("notes.txt"), "doc").unwrap();
        std::fs::write(
            core_directory.join("clk_wiz_0_stub.v"),
            "module clk_wiz_0(input clk_in, output clk_out); endmodule\n",
        )
        .unwrap();
        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"IP Build","board":"Alchitry Au","top":"top","sourceFiles":[{"file":{"type":"StringFile","path":"top.luc","content":"module top (input clk, output led) {\n    clk_wiz_0 wiz (.clk_in(clk))\n    always {\n        led = wiz.clk_out\n    }\n}\n"}}],"ipCores":[{"name":"clk_wiz_0","stub":{"type":"DiskFile","path":"cores/clk_wiz_0/clk_wiz_0_stub.v"},"files":[{"type":"DiskFile","path":"cores/clk_wiz_0/clk_wiz_0.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );
        let build_directory = project_root.join("build");
        let stale = build_directory.join("cores").join("removed_core");
        std::fs::create_dir_all(&stale).unwrap();

        let prepared = prepare(&mut workspace, &build_directory).unwrap();

        let staged_core = build_directory.join("cores").join("clk_wiz_0");
        let staged_xci = staged_core.join("clk_wiz_0.xci");
        assert!(staged_xci.is_file());
        assert!(staged_core.join("clk_wiz_0.dcp").is_file());
        assert!(staged_core.join("clk_wiz_0.xdc").is_file());
        assert!(staged_core.join("doc").join("notes.txt").is_file());
        assert!(!stale.exists(), "stale staged cores must be removed");
        // The black-box stub must not be synthesized alongside the real IP.
        let source_names = std::fs::read_dir(&prepared.source_directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert!(
            source_names.iter().all(|name| !name.contains("stub")),
            "{source_names:?}"
        );
        let script = std::fs::read_to_string(&prepared.script).unwrap();
        let expected_xci = staged_xci.to_string_lossy().replace('\\', "/");
        assert!(
            script.contains(&format!("read_ip [list {{{expected_xci}}}]")),
            "{script}"
        );
        assert!(script.contains("synth_ip $ip_cores"));
        assert!(
            script.find("synth_ip").unwrap() < script.find("synth_design").unwrap(),
            "{script}"
        );
        std::fs::remove_dir_all(project_root).unwrap();
    }

    #[test]
    fn xci_file_references_support_json_and_xml_formats() {
        let json =
            r#"{"parameters":{"XML_INPUT_FILE":[{"value":"../managed_ip_project/mig.prj"}]}}"#;
        assert_eq!(xci_file_references(json), ["../managed_ip_project/mig.prj"]);

        let xml = r#"<xci><parameter name="XML_INPUT_FILE">../managed_ip_project/mig.prj</parameter></xci>"#;
        assert_eq!(xci_file_references(xml), ["../managed_ip_project/mig.prj"]);
    }

    #[test]
    fn relative_xci_references_accept_windows_separators() {
        assert_eq!(
            resolve_relative_reference(
                Path::new("/build/cores/mig_7series_0"),
                r"..\managed_ip_project\mig.prj"
            ),
            PathBuf::from("/build/cores/managed_ip_project/mig.prj")
        );
    }

    #[test]
    fn staging_mig_copies_its_referenced_project_file() {
        use alchitry_library::ComponentLibrary;

        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-mig-ip-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project_root);
        let core_directory = project_root.join("cores").join("mig_7series_0");
        let managed_ip_directory = project_root.join("cores").join("managed_ip_project");
        std::fs::create_dir_all(&core_directory).unwrap();
        std::fs::create_dir_all(&managed_ip_directory).unwrap();
        let xci_text =
            r#"{"parameters":{"XML_INPUT_FILE":[{"value":"../managed_ip_project/mig.prj"}]}}"#;
        std::fs::write(core_directory.join("mig_7series_0.xci"), xci_text).unwrap();
        std::fs::write(
            managed_ip_directory.join("mig.prj"),
            "MIG project contents\n",
        )
        .unwrap();

        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"MIG IP","ipCores":[{"name":"mig_7series_0","files":[{"type":"DiskFile","path":"cores/mig_7series_0/mig_7series_0.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );
        let inputs = workspace.build_inputs();
        let build_cores_directory = project_root.join("build").join("cores");

        let staged_xci = stage_ip_core(&inputs.ip_cores[0], &build_cores_directory)
            .unwrap()
            .unwrap();

        let staged_mig_prj = build_cores_directory
            .join("managed_ip_project")
            .join("mig.prj");
        assert_eq!(
            std::fs::read_to_string(staged_mig_prj).unwrap(),
            "MIG project contents\n"
        );
        assert_eq!(std::fs::read_to_string(staged_xci).unwrap(), xci_text);
        std::fs::remove_dir_all(project_root).unwrap();
    }

    #[test]
    fn staging_rewrites_references_that_escape_the_cores_directory() {
        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-xci-reference-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&project_root);
        let source_xci = project_root
            .join("cores")
            .join("test_ip")
            .join("test_ip.xci");
        let staged_xci = project_root
            .join("build")
            .join("cores")
            .join("test_ip")
            .join("test_ip.xci");
        let cores_directory = project_root.join("build").join("cores");
        let referenced_file = project_root.join("mig.prj");
        std::fs::create_dir_all(source_xci.parent().unwrap()).unwrap();
        std::fs::create_dir_all(staged_xci.parent().unwrap()).unwrap();
        std::fs::write(&referenced_file, "MIG project contents\n").unwrap();
        let xci_text = r#"{"parameters":{"XML_INPUT_FILE":[{"value":"../../mig.prj"}]}}"#;
        std::fs::write(&source_xci, xci_text).unwrap();
        std::fs::write(&staged_xci, xci_text).unwrap();

        stage_xci_references(&source_xci, &staged_xci, &cores_directory).unwrap();

        let staged_value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&staged_xci).unwrap()).unwrap();
        let rewritten = staged_value["parameters"]["XML_INPUT_FILE"][0]["value"]
            .as_str()
            .expect("rewritten XCI reference should be a string");
        assert!(Path::new(rewritten).is_absolute(), "{rewritten}");
        assert_eq!(
            Path::new(rewritten).canonicalize().unwrap(),
            referenced_file.canonicalize().unwrap()
        );
        std::fs::remove_dir_all(project_root).unwrap();
    }

    #[test]
    fn prepare_uses_an_absolute_build_directory() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Au));
        let relative = PathBuf::from("..")
            .join("..")
            .join("target")
            .join(format!("build-relative-test-{}", std::process::id()));

        let prepared = prepare(&mut workspace, &relative).unwrap();

        assert!(prepared.directory.is_absolute());
        assert!(prepared.script.is_absolute());
        std::fs::remove_dir_all(prepared.directory).unwrap();
    }

    #[test]
    fn prepare_refuses_a_project_with_semantic_errors() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (output result) {\n    always {\n        result = missing\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        workspace.set_board(Some(Board::Au));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-error-test-{}", std::process::id()));

        let error = prepare(&mut workspace, &directory).unwrap_err();

        assert!(matches!(error, BuildError::Diagnostics(_)));
        assert!(!directory.exists());
    }

    #[test]
    fn simulation_staging_enables_is_sim_and_includes_only_required_primitives() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "top.luc",
                "module top (input data, output positive, output negative, output simulation) {\n    OBUFDS buffer (.I(data), .O(positive), .OB(negative))\n    always {\n        simulation = $is_sim()\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("sim-stage-test-{}", std::process::id()));

        let staged = stage_sources(&mut workspace, &directory, StageTarget::Simulation).unwrap();

        let translated = staged
            .translation
            .files
            .iter()
            .find(|file| file.name == "top.sv")
            .unwrap();
        assert!(translated.text.contains("simulation = 1'b1"));
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("OBUFDS"))
        }));
        assert!(staged.extra_toplevels.contains(&"glbl".to_owned()));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn simulation_staging_rejects_top_level_inouts() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top (inout io) {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("sim-inout-test-{}", std::process::id()));

        let error = stage_sources(&mut workspace, &directory, StageTarget::Simulation).unwrap_err();

        assert!(
            error.to_string().contains("top-level inout port 'io'"),
            "{error:?}"
        );
    }

    #[test]
    fn simulation_staging_uses_ip_simulation_netlists_instead_of_stubs() {
        use alchitry_library::ComponentLibrary;

        let project_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("sim-ip-stage-test-{}", std::process::id()));
        let ip_directory = project_root.join("ip");
        std::fs::create_dir_all(&ip_directory).unwrap();
        std::fs::write(
            ip_directory.join("simple_ip.sv"),
            "module simple_ip(input logic a, output logic y); assign y = a; endmodule\n",
        )
        .unwrap();
        std::fs::write(
            ip_directory.join("simple_core.xci"),
            r#"{"vlnv":"vendor:library:simple_ip:1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            ip_directory.join("simple_core_sim_netlist.v"),
            "module simple_ip(input a, output y); assign y = ~a; endmodule\n",
        )
        .unwrap();
        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"Simulation IP","top":"top","sourceFiles":[{"file":{"type":"StringFile","path":"top.luc","content":"module top (input data, output result) {\n    simple_ip instance (.a(data), .y(result))\n}\n"}}],"ipCores":[{"name":"simple_core","stub":{"type":"DiskFile","path":"ip/simple_ip.sv"},"files":[{"path":"ip/simple_core.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );

        let staged = stage_sources(
            &mut workspace,
            project_root.join("build"),
            StageTarget::Simulation,
        )
        .unwrap();

        let staged_text = staged
            .sources
            .iter()
            .map(|source| std::fs::read_to_string(source).unwrap_or_default())
            .collect::<String>();
        assert!(staged_text.contains("assign y = ~a"));
        assert!(!staged_text.contains("assign y = a;"));
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("simple_core_sim_netlist"))
        }));
        std::fs::remove_dir_all(project_root).unwrap();
    }

    #[test]
    fn prepare_io_v1_demo_flattens_multidimensional_ports_in_xdc() {
        use alchitry_library::ComponentLibrary;

        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let project_path = workspace_root
            .join("crates/alchitry_library/library/projects/Lucid/Io V1 Demo/Io V1 Demo.alp");
        let project_text = std::fs::read_to_string(&project_path).unwrap();
        let mut workspace = Workspace::new();
        workspace.load_project(&project_path, &project_text, &ComponentLibrary::default());

        let build_directory = workspace_root
            .join("target")
            .join(format!("build-io-v1-stage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&build_directory);

        let prepared = prepare(&mut workspace, &build_directory).unwrap();
        let top_sv =
            std::fs::read_to_string(prepared.source_directory.join("alchitry_top.sv")).unwrap();
        assert!(
            top_sv.contains("output logic [(24)-1:0] io_led"),
            "{top_sv}"
        );
        assert!(top_sv.contains("input logic [(24)-1:0] io_dip"), "{top_sv}");

        let xdc =
            std::fs::read_to_string(prepared.constraint_directory.join("alchitry.xdc")).unwrap();
        let sanitized = crate::xray::sanitize_xdc(&xdc);
        for bit in 0..24 {
            assert!(
                xdc.contains(&format!("[get_ports {{io_led[{bit}]}}]")),
                "missing io_led[{bit}] in:\n{xdc}"
            );
            assert!(
                xdc.contains(&format!("[get_ports {{io_dip[{bit}]}}]")),
                "missing io_dip[{bit}] in:\n{xdc}"
            );
            assert!(
                sanitized.contains(&format!("[get_ports io_led[{bit}]]")),
                "missing sanitized io_led[{bit}] in:\n{sanitized}"
            );
            assert!(
                sanitized.contains(&format!("[get_ports io_dip[{bit}]]")),
                "missing sanitized io_dip[{bit}] in:\n{sanitized}"
            );
        }
        assert!(!xdc.contains("io_led[0][0]"), "{xdc}");
        assert!(!xdc.contains("io_led[2][7]"), "{xdc}");
        assert!(!xdc.contains("io_dip[0][0]"), "{xdc}");
        assert!(!xdc.contains("io_dip[2][7]"), "{xdc}");

        std::fs::remove_dir_all(build_directory).unwrap();
    }

    #[test]
    fn prepare_stages_native_xdc_for_xilinx_and_pcf_sdc_for_lattice_without_acf() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!(
                "build-native-constraints-test-{}",
                std::process::id()
            ));
        let _ = std::fs::remove_dir_all(&root);

        // Xilinx project constrained purely with XDC.
        let mut xilinx = Workspace::new();
        xilinx
            .upsert_file(
                "top.luc",
                "module top (input clk, output led) { always { led = clk } }\n",
                FileRole::Source,
            )
            .unwrap();
        xilinx
            .upsert_file(
                "constraints/board.xdc",
                "set_property PACKAGE_PIN N14 [get_ports {clk}]\nset_property PACKAGE_PIN K13 [get_ports {led}]\n",
                FileRole::Source,
            )
            .unwrap();
        xilinx.set_top(Some("top".to_owned()));
        xilinx.set_board(Some(Board::Au));
        let prepared_au = prepare(&mut xilinx, root.join("au")).unwrap();
        let script = std::fs::read_to_string(&prepared_au.script).unwrap();
        assert!(script.contains("board.xdc"), "{script}");

        // Lattice project constrained purely with PCF + SDC.
        let mut lattice = Workspace::new();
        lattice
            .upsert_file(
                "top.luc",
                "module top (input clk, output led) { always { led = clk } }\n",
                FileRole::Source,
            )
            .unwrap();
        lattice
            .upsert_file(
                "constraints/board.pcf",
                "set_io clk P7\nset_io led J11\n",
                FileRole::Source,
            )
            .unwrap();
        lattice
            .upsert_file(
                "constraints/timing.sdc",
                "create_clock -name clk -period 10.0 [get_ports clk]\n",
                FileRole::Source,
            )
            .unwrap();
        lattice.set_top(Some("top".to_owned()));
        lattice.set_board(Some(Board::Cu));
        let prepared_cu = prepare(&mut lattice, root.join("cu")).unwrap();
        let prj = std::fs::read_to_string(&prepared_cu.script).unwrap();
        assert!(prj.contains("timing.sdc"), "{prj}");
        assert!(
            std::fs::read_dir(&prepared_cu.constraint_directory)
                .unwrap()
                .filter_map(Result::ok)
                .any(|entry| entry.file_name().to_string_lossy().contains("board.pcf"))
        );

        std::fs::remove_dir_all(root).unwrap();
    }
}
