use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use alchitry_boards::FpgaFamily;
use alchitry_constraints::{
    SvPortNaming, default_board_bitstream_xdc, to_pcf_with_naming, to_sdc_with_naming,
    to_xdc_with_bitstream_xdc_and_naming,
};
use alchitry_diagnostics::Severity;
use alchitry_project::{CONSTRAINT_DIR, CORES_DIR, Language, SOURCE_DIR, Workspace};

use crate::{Artix7Backend, BuildError, Ice40Backend, PreparedBuild, StagedSources, scripts};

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
    prepare_with_config(workspace, directory, None)
}

pub(crate) fn prepare_with_config(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    config: Option<&crate::BuildConfig>,
) -> Result<PreparedBuild, BuildError> {
    let started_at = SystemTime::now();
    let directory = std::path::absolute(directory.as_ref())?;
    let staged = stage_sources_inner(workspace, &directory, false)?;
    let inputs = workspace.build_inputs();
    let board = inputs.board.ok_or(BuildError::MissingBoard)?;
    let bitstream_xdc = workspace
        .effective_bitstream_xdc()
        .unwrap_or_else(|| default_board_bitstream_xdc(board));
    let top = inputs.top.clone().ok_or(BuildError::MissingTop)?;
    let top_ports = workspace
        .top_ports()
        .ok_or_else(|| BuildError::InvalidTop(top.clone()))?;
    let mut translation = staged.translation;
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
    let mut warnings = Vec::new();

    let constraint_set = workspace.constraint_set();
    let native_clocks = workspace.native_clock_constraints();

    if let Some(alp_path) = workspace.project_info().map(|info| info.path.clone()) {
        match alchitry_project::DebugConfig::try_load_sidecar(&alp_path) {
            Ok(Some(debug_cfg)) if debug_cfg.enabled => {
                let resolved_clock_freq_hz = debug_cfg.domains.first().and_then(|domain| {
                    crate::debug_build::resolve_clock_freq_from_constraints_and_native(
                        &domain.clock,
                        &constraint_set,
                        &native_clocks,
                    )
                });
                let mut staged_sv_files = Vec::new();
                let mut staged_sv_headers = Vec::new();
                for file in &inputs.source_files {
                    match file.language {
                        Language::SystemVerilog => {
                            let extension = file
                                .path
                                .extension()
                                .and_then(|extension| extension.to_str())
                                .unwrap_or("sv");
                            staged_sv_files.push(sv_adapter::StagedSvFile {
                                staged_name: staged_name(file.id.0, &file.path, extension),
                                path: file.path.clone(),
                                text: file.text.clone(),
                            });
                        }
                        Language::SystemVerilogHeader => {
                            staged_sv_headers.push(sv_adapter::SvSource {
                                file: file.id,
                                path: file.path.clone(),
                                text: file.text.clone(),
                            });
                        }
                        _ => {}
                    }
                }
                crate::debug_build::stage_debug_instrumentation_with_library(
                    &mut translation,
                    &mut staged_sv_files,
                    &staged_sv_headers,
                    &sv_top,
                    board,
                    &debug_cfg,
                    &directory,
                    workspace.component_library(),
                    resolved_clock_freq_hz,
                )
                .map_err(|err| BuildError::Unsupported(vec![err]))?;
                let mut seen: HashSet<PathBuf> = source_list.iter().cloned().collect();
                for sv_file in &staged_sv_files {
                    let destination = source_directory.join(&sv_file.staged_name);
                    fs::write(&destination, &sv_file.text)?;
                    if seen.insert(destination.clone()) {
                        source_list.push(destination);
                    }
                }
                for generated in &translation.files {
                    let destination = source_directory.join(&generated.name);
                    fs::write(&destination, &generated.text)?;
                    if seen.insert(destination.clone()) {
                        source_list.push(destination);
                    }
                }
            }
            Ok(_) => {
                let stale_manifest = directory.join(crate::DEBUG_MANIFEST_FILE);
                if stale_manifest.is_file() {
                    let _ = fs::remove_file(stale_manifest);
                }
            }
            Err(err) => return Err(BuildError::Unsupported(vec![err])),
        }
    }

    let mut xci_files = Vec::new();
    let cores_directory = directory.join(CORES_DIR);
    if cores_directory.exists() {
        fs::remove_dir_all(&cores_directory)?;
    }
    for core in &inputs.ip_cores {
        xci_files.extend(stage_ip_core(core, &cores_directory)?);
    }

    let project_root = workspace
        .project_info()
        .and_then(|info| info.path.parent().map(Path::to_path_buf));
    let cdc_sv_root = match elaborate_cdc_hierarchy(
        &source_directory,
        project_root.as_deref(),
        &inputs,
        &translation,
        &sv_top,
    ) {
        CdcHierarchyOutcome::NotNeeded => None,
        CdcHierarchyOutcome::Elaborated(root) => Some(root),
        CdcHierarchyOutcome::Failed(reason) => {
            warnings.push(format!(
                "Warning: failed to elaborate SystemVerilog hierarchy for top `{sv_top}` ({reason}); auto-generated CDC constraints for submodules instantiated under SystemVerilog may be incomplete."
            ));
            None
        }
    };

    if board.family() == FpgaFamily::Artix7 {
        let sv_naming = match config.map(|cfg| cfg.artix7_backend) {
            Some(Artix7Backend::OpenSource) => SvPortNaming::FlattenedPacked,
            _ => SvPortNaming::Vivado,
        };
        fs::write(
            constraint_directory.join("alchitry.xdc"),
            to_xdc_with_bitstream_xdc_and_naming(
                &constraint_set,
                &top_ports,
                &bitstream_xdc,
                sv_naming,
            ),
        )?;
        for (sv_module, ref_xdc) in crate::cdc_constraints::vivado_ref_xdcs_with_hierarchy(
            &translation.name_map,
            &sv_top,
            cdc_sv_root.as_ref(),
        ) {
            fs::write(
                constraint_directory.join(format!(
                    "{}{sv_module}.xdc",
                    crate::cdc_constraints::VIVADO_REF_XDC_PREFIX
                )),
                ref_xdc,
            )?;
        }
    } else {
        let sv_naming = match config.map(|cfg| cfg.ice40_backend) {
            Some(Ice40Backend::OpenSource) => SvPortNaming::FlattenedPacked,
            _ => SvPortNaming::Vivado,
        };
        fs::write(
            constraint_directory.join("alchitry.pcf"),
            to_pcf_with_naming(&constraint_set, &top_ports, sv_naming),
        )?;
        fs::write(
            constraint_directory.join("alchitry.sdc"),
            to_sdc_with_naming(&constraint_set, &top_ports, sv_naming),
        )?;
        let component_sdc = crate::cdc_constraints::icecube_component_sdc_with_hierarchy(
            &translation.name_map,
            &sv_top,
            cdc_sv_root.as_ref(),
        );
        if !component_sdc.is_empty() {
            fs::write(
                constraint_directory.join("alchitry_components.sdc"),
                component_sdc,
            )?;
        }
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
    let compile_spec = crate::compile_spec::HdlCompileSpec::new(
        &sv_top,
        &source_directory,
        &source_list,
        &staged.include_dirs,
        &staged.defines,
    );
    xci_files.sort();
    let vivado_options = match config {
        Some(cfg) => scripts::VivadoScriptOptions {
            jobs: Some(cfg.jobs.max(1)),
            strategy: cfg.timing_strategy,
            always_save_checkpoint: cfg.always_save_vivado_checkpoint,
        },
        None => scripts::VivadoScriptOptions::default(),
    };
    let script = if board.family() == FpgaFamily::Artix7 {
        let script = directory.join("project.tcl");
        fs::write(
            &script,
            scripts::vivado_script_for_spec(
                board,
                &compile_spec,
                &constraint_directory,
                &xci_files,
                vivado_options,
            ),
        )?;
        script
    } else {
        let project = directory.join("alchitry_syn.prj");
        fs::write(
            &project,
            scripts::icecube_project_for_spec(board, &compile_spec, &constraint_directory),
        )?;
        project
    };
    Ok(PreparedBuild {
        directory,
        source_directory,
        constraint_directory,
        sources: compile_spec.hdl_sources,
        include_dirs: staged.include_dirs,
        defines: staged.defines,
        board,
        top,
        sv_top,
        script,
        translation,
        started_at,
        warnings,
    })
}

pub fn stage_sources(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
) -> Result<StagedSources, BuildError> {
    stage_sources_inner(workspace, directory, true)
}

fn stage_sources_inner(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
    order_sources: bool,
) -> Result<StagedSources, BuildError> {
    let diagnostics = workspace.diagnostics();
    let errors = diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(BuildError::Diagnostics(errors));
    }

    let inputs = workspace.build_inputs();
    let options = lucid_sv::TranslateOptions {
        simulation: false,
        ..Default::default()
    };
    let mut translation = workspace.translate_with(&options);
    let errors = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .cloned()
        .collect::<Vec<_>>();
    if !errors.is_empty() {
        return Err(BuildError::Translation(errors));
    }

    let mut seen_sv_modules: HashSet<String> = translation
        .name_map
        .all_modules()
        .map(|module| module.sv_module.clone())
        .collect();
    for sv_module in workspace.sv_timing_name_map_modules() {
        if seen_sv_modules.insert(sv_module.sv_module.clone()) {
            translation.name_map.sv_modules.push(sv_module);
        }
    }

    let directory = directory.as_ref();
    let source_directory = directory.join(SOURCE_DIR);
    reset_directory(&source_directory)?;
    let project_root = workspace
        .project_info()
        .and_then(|info| info.path.parent().map(Path::to_path_buf));
    let mut sources = Vec::new();
    let mut include_dirs = vec![source_directory.clone()];
    let mut include_seen = HashSet::from([source_directory.clone()]);
    for file in &inputs.source_files {
        match file.language {
            Language::Lucid => continue,
            Language::SystemVerilogHeader => {
                let rel = staged_header_relative_path(&file.path, project_root.as_deref());
                let destination = source_directory.join(rel);
                if let Some(parent) = destination.parent() {
                    fs::create_dir_all(parent)?;
                    if include_seen.insert(parent.to_path_buf()) {
                        include_dirs.push(parent.to_path_buf());
                    }
                }
                fs::write(&destination, &file.text)?;
            }
            _ => {
                let extension = file
                    .path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("sv");
                let destination =
                    source_directory.join(staged_name(file.id.0, &file.path, extension));
                fs::write(&destination, &file.text)?;
                sources.push(destination);
            }
        }
    }

    for dir in &inputs.sv_include_dirs {
        let resolved = if dir.is_relative() {
            std::path::absolute(dir).unwrap_or_else(|_| dir.clone())
        } else {
            dir.clone()
        };
        if include_seen.insert(resolved.clone()) {
            include_dirs.push(resolved);
        }
    }

    for generated in &translation.files {
        let destination = source_directory.join(&generated.name);
        fs::write(&destination, &generated.text)?;
        sources.push(destination);
    }
    if order_sources {
        sources = sv_adapter::order_sv_source_paths(&sources);
    }
    let name_map = translation
        .name_map_json()
        .map_err(|error| BuildError::Io(std::io::Error::other(error.to_string())))?;
    fs::write(source_directory.join("name_map.json"), name_map)?;

    Ok(StagedSources {
        source_directory,
        sources,
        include_dirs,
        defines: inputs.sv_defines,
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

fn staged_header_relative_path(path: &Path, project_root: Option<&Path>) -> PathBuf {
    if let Some(root) = project_root {
        let source_root = root.join(SOURCE_DIR);
        if let Ok(rel) = path.strip_prefix(&source_root)
            && !rel.as_os_str().is_empty()
            && rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return rel.to_path_buf();
        }
        if let Ok(rel) = path.strip_prefix(root)
            && !rel.as_os_str().is_empty()
            && rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return rel.to_path_buf();
        }
    }
    if path.is_relative() {
        let stripped = path.strip_prefix(SOURCE_DIR).unwrap_or(path);
        if !stripped.as_os_str().is_empty()
            && stripped
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return stripped.to_path_buf();
        }
    }
    path.file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("header.svh"))
}

enum CdcHierarchyOutcome {
    NotNeeded,
    Elaborated(sv_adapter::SvElaboratedModule),
    Failed(&'static str),
}

/// Elaborates the staged SV + translated Lucid design starting at `sv_top` when the project
/// mixes SystemVerilog with CDC-annotated Lucid modules (such as an SV top or SV intermediary
/// instantiating `reset_conditioner` or `async_fifo`).
fn elaborate_cdc_hierarchy(
    source_directory: &Path,
    project_root: Option<&Path>,
    inputs: &alchitry_project::BuildInputs,
    translation: &lucid_sv::Translation,
    sv_top: &str,
) -> CdcHierarchyOutcome {
    let has_cdc = translation
        .name_map
        .all_modules()
        .any(|module| !module.timing_constraints.is_empty());
    if !has_cdc {
        return CdcHierarchyOutcome::NotNeeded;
    }
    let has_sv_files = inputs
        .source_files
        .iter()
        .any(|file| file.language == Language::SystemVerilog);
    let top_in_name_map = translation
        .name_map
        .modules
        .iter()
        .any(|module| module.sv_module == sv_top);
    if !has_sv_files && top_in_name_map {
        return CdcHierarchyOutcome::NotNeeded;
    }

    let mut sv_sources = Vec::new();
    let mut sv_headers = Vec::new();
    let mut next_id = 1u32;
    for file in &inputs.source_files {
        match file.language {
            Language::SystemVerilog => {
                let extension = file
                    .path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .unwrap_or("sv");
                let staged_path =
                    source_directory.join(staged_name(file.id.0, &file.path, extension));
                let text = fs::read_to_string(&staged_path).unwrap_or_else(|_| file.text.clone());
                sv_sources.push(sv_adapter::SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text,
                });
                next_id = next_id.max(file.id.0.saturating_add(1));
            }
            Language::SystemVerilogHeader => {
                sv_headers.push(sv_adapter::SvSource {
                    file: file.id,
                    path: file.path.clone(),
                    text: file.text.clone(),
                });
                next_id = next_id.max(file.id.0.saturating_add(1));
            }
            _ => {}
        }
    }
    for generated in &translation.files {
        sv_sources.push(sv_adapter::SvSource {
            file: alchitry_diagnostics::FileId(next_id),
            path: source_directory.join(&generated.name),
            text: generated.text.clone(),
        });
        next_id = next_id.saturating_add(1);
    }

    let mut include_dirs = Vec::new();
    let source_root = project_root
        .map(|root| root.join(SOURCE_DIR))
        .unwrap_or_else(|| PathBuf::from(SOURCE_DIR));
    include_dirs.push(source_root);
    for dir in &inputs.sv_include_dirs {
        let resolved = if dir.is_relative() {
            std::path::absolute(dir).unwrap_or_else(|_| dir.clone())
        } else {
            dir.clone()
        };
        if !include_dirs.contains(&resolved) {
            include_dirs.push(resolved);
        }
    }
    if !include_dirs.contains(&source_directory.to_path_buf()) {
        include_dirs.push(source_directory.to_path_buf());
    }

    let Some(session) = sv_adapter::SvElaborationSession::new_with_config(
        &sv_sources,
        &sv_headers,
        &[],
        &inputs.sv_defines,
        &include_dirs,
        &[],
    ) else {
        return CdcHierarchyOutcome::Failed("could not create SystemVerilog elaboration session");
    };
    match session.elaborate_module(sv_top, &[]) {
        Some(root) => CdcHierarchyOutcome::Elaborated(root),
        None => CdcHierarchyOutcome::Failed("top module elaboration returned no hierarchy"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use alchitry_boards::Board;
    use alchitry_project::{FileRole, Workspace};

    use super::{
        prepare, resolve_relative_reference, stage_ip_core, stage_xci_references,
        xci_file_references,
    };
    use crate::BuildError;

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
        std::fs::write(
            project_root.join("top.luc"),
            "module top (input clk, output led) {\n    clk_wiz_0 wiz (.clk_in(clk))\n    always {\n        led = wiz.clk_out\n    }\n}\n",
        )
        .unwrap();
        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"IP Build","board":"Alchitry Au","top":"top","sourceFiles":[{"file":{"type":"DiskFile","path":"top.luc"}}],"ipCores":[{"name":"clk_wiz_0","stub":{"type":"DiskFile","path":"cores/clk_wiz_0/clk_wiz_0_stub.v"},"files":[{"type":"DiskFile","path":"cores/clk_wiz_0/clk_wiz_0.xci"}]}]}}"#,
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
    fn prepare_stages_native_xdc_for_xilinx_without_acf() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-native-xdc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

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

        let prepared_au = prepare(&mut xilinx, &root).unwrap();
        let script = std::fs::read_to_string(&prepared_au.script).unwrap();
        assert!(script.contains("board.xdc"), "{script}");

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn prepare_stages_native_pcf_and_sdc_for_lattice_without_acf() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("target")
            .join(format!("build-native-lattice-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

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

        let prepared_cu = prepare(&mut lattice, &root).unwrap();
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

    #[test]
    fn prepare_rejects_wrong_family_native_constraints() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-stage-wrong-family-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);

        let mut xilinx = Workspace::new();
        xilinx
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        xilinx
            .upsert_file("constraints/wrong.pcf", "set_io clk P7\n", FileRole::Source)
            .unwrap();
        xilinx.set_top(Some("top".to_owned()));
        xilinx.set_board(Some(Board::Au));
        assert!(matches!(
            prepare(&mut xilinx, root.join("au")),
            Err(BuildError::Diagnostics(_))
        ));

        let mut lattice = Workspace::new();
        lattice
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        lattice
            .upsert_file(
                "constraints/wrong.xdc",
                "set_property PACKAGE_PIN N14 [get_ports {clk}]\n",
                FileRole::Source,
            )
            .unwrap();
        lattice.set_top(Some("top".to_owned()));
        lattice.set_board(Some(Board::Cu));
        assert!(matches!(
            prepare(&mut lattice, root.join("cu")),
            Err(BuildError::Diagnostics(_))
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_reports_missing_board_missing_top_and_invalid_top() {
        let root =
            std::env::temp_dir().join(format!("alchitry-stage-errors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        let mut no_board = Workspace::new();
        no_board
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        no_board.set_top(Some("top".to_owned()));
        assert!(matches!(
            prepare(&mut no_board, root.join("no-board")),
            Err(BuildError::MissingBoard)
        ));

        let mut no_top = Workspace::new();
        no_top
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        no_top.set_board(Some(Board::Au));
        no_top.set_top(None);
        assert!(matches!(
            prepare(&mut no_top, root.join("no-top")),
            Err(BuildError::MissingTop)
        ));

        let mut bad_top = Workspace::new();
        bad_top.set_board(Some(Board::Au));
        bad_top.set_top(Some("nonexistent".to_owned()));
        assert!(matches!(
            prepare(&mut bad_top, root.join("bad-top")),
            Err(BuildError::InvalidTop(name)) if name == "nonexistent"
        ));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_sources_copies_raw_verilog_and_sv_with_sanitized_staged_names() {
        let root =
            std::env::temp_dir().join(format!("alchitry-stage-raw-hdl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(
            super::staged_name(7, Path::new("dir/my-mod 1.v"), "sv"),
            "7_my_mod_1.v"
        );
        assert_eq!(
            super::staged_name(3, Path::new("noext"), "sv"),
            "3_noext.sv"
        );

        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top () {}\n", FileRole::Source)
            .unwrap();
        workspace
            .upsert_file(
                "raw/helper-1.v",
                "module helper_1(); endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "raw/extra.sv",
                "module extra(); endmodule\n",
                FileRole::Source,
            )
            .unwrap();

        let staged = super::stage_sources(&mut workspace, &root).unwrap();
        let names: Vec<_> = staged
            .sources
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(
            names.iter().any(|n| n.ends_with("_helper_1.v")),
            "{names:?}"
        );
        assert!(names.iter().any(|n| n.ends_with("_extra.sv")), "{names:?}");
        assert!(names.iter().any(|n| n == "top.sv"), "{names:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_ip_core_handles_missing_xci_fallback_copy_and_skips_vivado_scratch_dirs() {
        use alchitry_project::IpCoreInfo;

        let root =
            std::env::temp_dir().join(format!("alchitry-stage-ip-edge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        // 1. xci == None returns Ok(None).
        let no_xci = IpCoreInfo {
            name: "empty".to_owned(),
            stub: None,
            xci: None,
            xci_file: None,
            files: Vec::new(),
            vlnv: None,
            part: None,
            sim_sources: Vec::new(),
            generated: false,
        };
        assert_eq!(stage_ip_core(&no_xci, &root.join("cores1")).unwrap(), None);

        // 2. Fallback copy when xci lives in a shared directory not matching core name or stem.
        let shared = root.join("shared_dir");
        std::fs::create_dir_all(&shared).unwrap();
        let loose_xci = shared.join("my_ip.xci");
        let helper = shared.join("helper.v");
        let unrelated = shared.join("unrelated.v");
        std::fs::write(&loose_xci, "{}").unwrap();
        std::fs::write(&helper, "module helper; endmodule\n").unwrap();
        std::fs::write(&unrelated, "module unrelated; endmodule\n").unwrap();

        let loose_core = IpCoreInfo {
            name: "custom_core".to_owned(),
            stub: None,
            xci: Some(loose_xci),
            xci_file: None,
            files: vec![helper],
            vlnv: None,
            part: None,
            sim_sources: Vec::new(),
            generated: false,
        };
        let staged = stage_ip_core(&loose_core, &root.join("cores2"))
            .unwrap()
            .unwrap();
        assert!(staged.is_file());
        assert!(staged.parent().unwrap().join("helper.v").is_file());
        assert!(!staged.parent().unwrap().join("unrelated.v").exists());

        // 3. Whole-directory copy skips .Xil, managed_ip_project, ip_user_files.
        let matching = root.join("clk_wiz");
        for sub in [".Xil", "managed_ip_project", "ip_user_files", "hdl"] {
            std::fs::create_dir_all(matching.join(sub)).unwrap();
            std::fs::write(matching.join(sub).join("f.txt"), "x").unwrap();
        }
        let matching_xci = matching.join("clk_wiz.xci");
        std::fs::write(&matching_xci, "{}").unwrap();
        let dir_core = IpCoreInfo {
            name: "clk_wiz".to_owned(),
            stub: None,
            xci: Some(matching_xci),
            xci_file: None,
            files: Vec::new(),
            vlnv: None,
            part: None,
            sim_sources: Vec::new(),
            generated: false,
        };
        let staged_dir_xci = stage_ip_core(&dir_core, &root.join("cores3"))
            .unwrap()
            .unwrap();
        let out_dir = staged_dir_xci.parent().unwrap();
        assert!(out_dir.join("hdl/f.txt").is_file());
        assert!(!out_dir.join(".Xil").exists());
        assert!(!out_dir.join("managed_ip_project").exists());
        assert!(!out_dir.join("ip_user_files").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_xci_references_escapes_xml_skips_absolute_and_deduplicates() {
        assert_eq!(super::escape_xml_text("a&b<c>"), "a&amp;b&lt;c&gt;");

        let root =
            std::env::temp_dir().join(format!("alchitry-stage-xml-ref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        #[cfg(windows)]
        let (special_name, expected_escaped) = ("a&b", "a&amp;b");
        #[cfg(not(windows))]
        let (special_name, expected_escaped) = ("a&b<c>", "a&amp;b&lt;c&gt;");
        let special_root = root.join(special_name);
        let source_xci = special_root.join("cores/test_ip/test_ip.xci");
        let staged_xci = special_root.join("build/cores/test_ip/test_ip.xci");
        let cores_dir = special_root.join("build/cores");
        let target = special_root.join("mig.prj");
        std::fs::create_dir_all(source_xci.parent().unwrap()).unwrap();
        std::fs::create_dir_all(staged_xci.parent().unwrap()).unwrap();
        std::fs::write(&target, "<Project/>").unwrap();

        let xml = r#"<xci>
            <p name="XML_INPUT_FILE">../../mig.prj</p>
            <p name="XML_INPUT_FILE">../../mig.prj</p>
            <p name="XML_INPUT_FILE">/abs/keep.prj</p>
        </xci>"#;
        assert_eq!(xci_file_references(xml), ["../../mig.prj", "/abs/keep.prj"]);
        std::fs::write(&source_xci, xml).unwrap();
        std::fs::write(&staged_xci, xml).unwrap();

        stage_xci_references(&source_xci, &staged_xci, &cores_dir).unwrap();
        let rewritten = std::fs::read_to_string(&staged_xci).unwrap();
        assert!(rewritten.contains(expected_escaped), "{rewritten}");
        assert!(rewritten.contains("/abs/keep.prj"), "{rewritten}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitized_core_name_replaces_unsafe_chars_and_handles_empty() {
        assert_eq!(super::sanitized_core_name(""), "ip_core");
        assert_eq!(super::sanitized_core_name("mig_7-v1"), "mig_7-v1");
        assert_eq!(super::sanitized_core_name("clk wiz/0"), "clk_wiz_0");
    }

    #[test]
    fn prepare_emits_cdc_constraints_for_lucid_component_under_sv_top() {
        use alchitry_boards::Board;
        use alchitry_project::{FileRole, Workspace};

        let lucid_sync = r#"
#[false_path(in -> stage)]
module my_sync (
    input clk,
    input in,
    output out
) {
    #[async_reg]
    dff stage[2](.clk(clk))
    always {
        stage.d = c{stage.q[0], in}
        out = stage.q[1]
    }
}
"#;
        let sv_top = r#"
module sv_top (
    input  logic clk,
    input  logic rst_n,
    output logic led
);
    my_sync u_sync (
        .clk(clk),
        .in(rst_n),
        .out(led)
    );
endmodule
"#;
        let acf = "\
STANDARD(LVCMOS33) {
    pin clk CLOCK FREQUENCY(100MHz);
    pin rst_n RESET;
    pin led LED0;
}
";

        for (board, expect_file) in [
            (Board::AuV2T35, "alchitry_ref_my_sync.xdc"),
            (Board::CuV2, "alchitry_components.sdc"),
        ] {
            let mut ws = Workspace::new();
            ws.set_board(Some(board));
            ws.set_top(Some("sv_top".to_owned()));
            ws.upsert_file("source/my_sync.luc", lucid_sync, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/sv_top.sv", sv_top, FileRole::Source)
                .unwrap();
            ws.upsert_file("constraint/pins.acf", acf, FileRole::Source)
                .unwrap();

            let dir = std::env::temp_dir().join(format!(
                "alchitry_sv_cdc_stage_{}_{board:?}",
                std::process::id(),
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let prepared = super::prepare(&mut ws, &dir).expect("prepare should succeed");
            let cdc_path = prepared.constraint_directory.join(expect_file);
            assert!(
                cdc_path.is_file(),
                "expected CDC constraint file {} for {board:?}",
                cdc_path.display()
            );
            let content = std::fs::read_to_string(&cdc_path).unwrap();
            assert!(content.contains("D_stage_q"), "{content}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn prepare_stages_sv_packages_headers_cdc_and_timing_name_map() {
        let base_pkg = "package base_pkg; localparam int W = 8; endpackage\n";
        let mid_pkg = "package mid_pkg; import base_pkg::*; localparam int W2 = W; endpackage\n";
        let header = "`define INIT_VAL 8'h5A\n";
        let legacy_v = "module legacy_buf(input wire d, output wire q); assign q = d; endmodule\n";
        let sv_sync = r#"
module sv_cdc_sync (
    input  logic clk,
    (* alchitry_false_path *) input logic async_in,
    output logic sync_out
);
    (* ASYNC_REG = "TRUE" *) logic [1:0] sync_ff;
    always_ff @(posedge clk) begin
        sync_ff <= {sync_ff[0], async_in};
    end
    assign sync_out = sync_ff[1];
endmodule
"#;
        let sv_top = r#"
`include "inc/defs.svh"
import mid_pkg::*;
module sv_top (
    input  logic clk,
    input  logic rst_n,
    output logic [W2-1:0] led
);
    logic rst_sync;
    logic buf_out;
    sv_cdc_sync u_sync (.clk(clk), .async_in(rst_n), .sync_out(rst_sync));
    legacy_buf u_buf (.d(rst_sync), .q(buf_out));
    logic [7:0] acc;
    always_ff @(posedge clk) begin
        if (buf_out) acc <= `INIT_VAL;
        else acc <= acc + 8'd1;
    end
    assign led = acc;
endmodule
"#;
        let acf = "\
STANDARD(LVCMOS33) {
    pin clk CLOCK
    pin rst_n RESET
    pin led[0] LED0
    pin led[1] LED1
    pin led[2] LED2
    pin led[3] LED3
    pin led[4] LED4
    pin led[5] LED5
    pin led[6] LED6
    pin led[7] LED7
}
";
        let xdc = "create_clock -name sys_clk -period 10.0 [get_ports {clk}]\n";
        let sdc = "create_clock -name sys_clk -period 10.0 [get_ports {clk}]\n";

        for (board, expect_cdc_file) in [
            (Board::AuV2T35, "alchitry_ref_sv_cdc_sync.xdc"),
            (Board::CuV2, "alchitry_components.sdc"),
        ] {
            let mut ws = Workspace::new_empty();
            ws.set_board(Some(board));
            ws.set_top(Some("sv_top".to_owned()));
            ws.upsert_file("source/inc/defs.svh", header, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/z_base_pkg.sv", base_pkg, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/a_mid_pkg.sv", mid_pkg, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/legacy_buf.v", legacy_v, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/sv_cdc_sync.sv", sv_sync, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/00_sv_top.sv", sv_top, FileRole::Source)
                .unwrap();
            ws.upsert_file("constraint/pins.acf", acf, FileRole::Source)
                .unwrap();
            if board == Board::AuV2T35 {
                ws.upsert_file("constraint/clocks.xdc", xdc, FileRole::Source)
                    .unwrap();
            } else {
                ws.upsert_file("constraint/clocks.sdc", sdc, FileRole::Source)
                    .unwrap();
            }

            let dir = std::env::temp_dir().join(format!(
                "alchitry_sv_full_stage_{}_{board:?}",
                std::process::id(),
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let prepared = super::prepare(&mut ws, &dir).expect("prepare should succeed");

            // Subdirectory header preserved & included
            assert!(prepared.source_directory.join("inc/defs.svh").is_file());
            assert!(
                prepared
                    .include_dirs
                    .contains(&prepared.source_directory.join("inc"))
            );

            // Package ordering in script
            let script = std::fs::read_to_string(&prepared.script).unwrap();
            let base_pos = script.find("z_base_pkg.sv").expect("base_pkg in script");
            let mid_pos = script.find("a_mid_pkg.sv").expect("mid_pkg in script");
            let top_pos = script.find("00_sv_top.sv").expect("top in script");
            assert!(base_pos < mid_pos && mid_pos < top_pos, "{script}");

            if board == Board::AuV2T35 {
                assert!(
                    script.contains("read_verilog [list {") && script.contains("legacy_buf.v}]"),
                    "legacy Verilog-2001 .v should omit -sv:\n{script}"
                );
                assert!(script.contains("/source/inc}"), "{script}");
            } else {
                assert!(
                    script.contains("set_option -include_path \"source;source/inc\""),
                    "{script}"
                );
            }

            // SV CDC constraints emitted
            let cdc_path = prepared.constraint_directory.join(expect_cdc_file);
            assert!(
                cdc_path.is_file(),
                "expected SV CDC file {} for {board:?}",
                cdc_path.display()
            );
            let cdc_text = std::fs::read_to_string(&cdc_path).unwrap();
            assert!(cdc_text.contains("async_in"), "{cdc_text}");

            // name_map.json includes SV modules and resolves SV timing endpoints
            let name_map_json =
                std::fs::read_to_string(prepared.source_directory.join("name_map.json")).unwrap();
            let parsed_map: lucid_sv::NameMap = serde_json::from_str(&name_map_json).unwrap();
            assert!(parsed_map.modules.is_empty());
            assert!(
                parsed_map
                    .sv_modules
                    .iter()
                    .any(|m| m.sv_module == "sv_top")
            );
            let resolver = crate::timing_map::NameMapResolver::new(&parsed_map, Some("sv_top"));
            let resolved = resolver
                .resolve("u_sync/sync_ff_reg[1]/C")
                .expect("resolve SV submodule register");
            assert_eq!(resolved.display, "u_sync.sync_ff[1]");
            assert_eq!(resolved.file.as_deref(), Some("source/sv_cdc_sync.sv"));

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn prepare_elaborates_cdc_hierarchy_when_sv_top_in_subdir_includes_header_under_source() {
        let lucid_sync = r#"
#[false_path(in -> stage)]
module my_sync (
    input clk,
    input in,
    output out
) {
    #[async_reg]
    dff stage[2](.clk(clk))
    always {
        stage.d = c{stage.q[0], in}
        out = stage.q[1]
    }
}
"#;
        let sv_top = r#"
`include "inc/cfg.svh"
module sv_top (
    input  logic clk,
    input  logic rst_n,
    output logic led
);
    `ifdef USE_SYNC
    my_sync u_sync (.clk(clk), .in(rst_n), .out(led));
    `else
    assign led = rst_n;
    `endif
endmodule
"#;
        let acf = "\
STANDARD(LVCMOS33) {
    pin clk CLOCK FREQUENCY(100MHz)
    pin rst_n RESET
    pin led LED0
}
";
        for (board, expected_file, expected_snippet) in [
            (Board::AuV2T35, "alchitry_ref_my_sync.xdc", "ASYNC_REG"),
            (Board::CuV2, "alchitry_components.sdc", "u_sync"),
        ] {
            let mut ws = Workspace::new_empty();
            ws.set_board(Some(board));
            ws.set_top(Some("sv_top".to_owned()));
            ws.upsert_file(
                "source/inc/cfg.svh",
                "`define USE_SYNC 1\n",
                FileRole::Source,
            )
            .unwrap();
            ws.upsert_file("source/my_sync.luc", lucid_sync, FileRole::Source)
                .unwrap();
            ws.upsert_file("source/rtl/sv_top.sv", sv_top, FileRole::Source)
                .unwrap();
            ws.upsert_file("constraint/pins.acf", acf, FileRole::Source)
                .unwrap();

            let dir = std::env::temp_dir().join(format!(
                "alchitry_sv_subdir_cdc_stage_{}_{board:?}",
                std::process::id(),
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let prepared = super::prepare(&mut ws, &dir).expect("prepare should succeed");
            let cdc_path = prepared.constraint_directory.join(expected_file);
            assert!(
                cdc_path.is_file(),
                "expected CDC constraint file {} after resolving `include \"inc/cfg.svh\"` from source/rtl/sv_top.sv",
                cdc_path.display()
            );
            let content = std::fs::read_to_string(&cdc_path).unwrap();
            assert!(
                content.contains(expected_snippet),
                "expected {expected_snippet:?} in {} for {board:?}, got:\n{content}",
                cdc_path.display()
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn relative_alp_include_dirs_are_not_double_joined_when_staging() {
        let test_root_rel = PathBuf::from("..")
            .join("..")
            .join("target")
            .join(format!("rel-inc-test-{}", std::process::id()));
        // Nest one level deeper than `../..` so double-joining `rel_dir` onto itself cannot
        // collapse back to `expected_inc` when Windows `std::path::absolute` resolves `..`.
        let rel_dir = test_root_rel.join("proj");
        let test_root_abs = std::path::absolute(&test_root_rel).unwrap();
        let abs_dir = test_root_abs.join("proj");
        let _ = std::fs::remove_dir_all(&test_root_abs);
        std::fs::create_dir_all(abs_dir.join("source")).unwrap();
        std::fs::create_dir_all(abs_dir.join("inc")).unwrap();
        std::fs::write(
            abs_dir.join("inc").join("defs.svh"),
            "`define LED_VAL 8'hA5\n",
        )
        .unwrap();
        std::fs::write(
            abs_dir.join("source").join("top.sv"),
            "`include \"defs.svh\"\nmodule top (output logic [7:0] led);\n    assign led = `LED_VAL;\nendmodule\n",
        )
        .unwrap();
        let alp_text = serde_json::json!({
            "project": {
                "type": "V1.3",
                "projectName": "rel_inc",
                "board": "Alchitry Au",
                "includeDirs": ["inc"],
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/top.sv" }, "top": true }
                ],
                "constraintFiles": []
            }
        })
        .to_string();
        let rel_alp = rel_dir.join("rel_inc.alp");
        std::fs::write(abs_dir.join("rel_inc.alp"), &alp_text).unwrap();

        let mut ws = Workspace::new_empty();
        ws.load_project(
            &rel_alp,
            alp_text,
            &alchitry_library::ComponentLibrary::default(),
        );

        let expected_inc = std::path::absolute(rel_dir.join("inc")).unwrap();
        let build_dir = abs_dir.join("build");
        let prepared = super::prepare(&mut ws, &build_dir).expect("prepare should succeed");
        assert!(
            prepared.include_dirs.iter().all(|dir| dir.is_absolute()),
            "expected all include_dirs to be absolute: {:?}",
            prepared.include_dirs
        );
        assert!(
            prepared.include_dirs.contains(&expected_inc),
            "expected {} in {:?}",
            expected_inc.display(),
            prepared.include_dirs
        );
        let canonical_expected = expected_inc.canonicalize().unwrap();
        assert!(
            prepared
                .include_dirs
                .iter()
                .any(|dir| dir.canonicalize().ok().as_ref() == Some(&canonical_expected)),
            "expected canonical {} in {:?}",
            canonical_expected.display(),
            prepared.include_dirs
        );
        let doubled = std::path::absolute(rel_dir.join(&rel_dir).join("inc")).unwrap();
        assert_ne!(
            super::normalize_path(&doubled),
            super::normalize_path(&expected_inc),
            "test setup must keep doubled include dir distinct from expected_inc"
        );
        assert!(
            !prepared.include_dirs.contains(&doubled),
            "include_dirs must not double-join relative project root: {:?}",
            prepared.include_dirs
        );
        let _ = std::fs::remove_dir_all(&test_root_abs);
    }

    #[test]
    fn open_source_backends_flatten_2d_packed_sv_top_ports_while_vivado_preserves_multidim() {
        let sv_top = "\
module sv_top (
    output logic [2:0][7:0] io_led,
    output logic [7:4] bus
);
    assign io_led = '0;
    assign bus = '0;
endmodule
";
        let acf = "\
STANDARD(LVCMOS33) {
    pin io_led[2][0] A2
    pin bus[4] A3
}
";
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(Board::Au));
        ws.set_top(Some("sv_top".to_owned()));
        ws.upsert_file("source/sv_top.sv", sv_top, FileRole::Source)
            .unwrap();
        ws.upsert_file("constraint/pins.acf", acf, FileRole::Source)
            .unwrap();

        let dir_vivado = std::env::temp_dir().join(format!(
            "alchitry_sv_port_naming_vivado_{}",
            std::process::id()
        ));
        let dir_oss = std::env::temp_dir().join(format!(
            "alchitry_sv_port_naming_oss_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir_vivado);
        let _ = std::fs::remove_dir_all(&dir_oss);

        let vivado_cfg = crate::BuildConfig {
            artix7_backend: crate::Artix7Backend::Vivado,
            ..Default::default()
        };
        let prep_vivado =
            super::prepare_with_config(&mut ws, &dir_vivado, Some(&vivado_cfg)).unwrap();
        let xdc_vivado =
            std::fs::read_to_string(prep_vivado.constraint_directory.join("alchitry.xdc")).unwrap();
        assert!(
            xdc_vivado.contains("[get_ports {io_led[2][0]}]"),
            "{xdc_vivado}"
        );
        assert!(xdc_vivado.contains("[get_ports {bus[4]}]"), "{xdc_vivado}");

        let oss_cfg = crate::BuildConfig {
            artix7_backend: crate::Artix7Backend::OpenSource,
            ..Default::default()
        };
        let prep_oss = super::prepare_with_config(&mut ws, &dir_oss, Some(&oss_cfg)).unwrap();
        let xdc_oss =
            std::fs::read_to_string(prep_oss.constraint_directory.join("alchitry.xdc")).unwrap();
        assert!(xdc_oss.contains("[get_ports {io_led[16]}]"), "{xdc_oss}");
        assert!(xdc_oss.contains("[get_ports {bus[4]}]"), "{xdc_oss}");

        let _ = std::fs::remove_dir_all(&dir_vivado);
        let _ = std::fs::remove_dir_all(&dir_oss);
    }

    #[test]
    fn elaborate_cdc_hierarchy_reports_failure_instead_of_silently_returning_none() {
        let translation = lucid_sv::Translation {
            files: Vec::new(),
            name_map: lucid_sv::NameMap {
                modules: vec![lucid_sv::ModuleName {
                    lucid_module: "sync".into(),
                    lucid_file: "source/sync.luc".into(),
                    sv_module: "sync".into(),
                    sv_file: "sync.sv".into(),
                    signals: vec![],
                    instances: vec![],
                    timing_constraints: vec![lucid_sv::ModuleTimingConstraint::AsyncReg {
                        endpoint: lucid_sv::TimingEndpoint::Register {
                            sv_name: "D_s_q".into(),
                            indices: vec![],
                        },
                    }],
                }],
                sv_modules: vec![],
            },
            diagnostics: vec![],
            hls_reports: vec![],
        };
        let inputs = alchitry_project::BuildInputs {
            board: Some(Board::Au),
            top: Some("missing_sv_top".into()),
            source_files: vec![],
            constraint_files: vec![],
            ip_cores: vec![],
            sv_defines: vec![],
            sv_include_dirs: vec![],
        };
        let outcome = super::elaborate_cdc_hierarchy(
            Path::new("."),
            None,
            &inputs,
            &translation,
            "missing_sv_top",
        );
        assert!(matches!(outcome, super::CdcHierarchyOutcome::Failed(_)));
    }
}
