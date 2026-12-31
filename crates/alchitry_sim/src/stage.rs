use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use alchitry_boards::Board;
use alchitry_diagnostics::Severity;
use alchitry_project::{Language, SOURCE_DIR, Workspace};
use lucid_sv::{ExternalLucidInstance, TranslateOptions, Translation};

use crate::SimError;

#[derive(Clone, Debug)]
pub struct StagedDesign {
    pub source_directory: PathBuf,
    pub sources: Vec<PathBuf>,
    pub includes: Vec<PathBuf>,
    pub extra_toplevels: Vec<String>,
    pub translation: Translation,
}

pub fn stage(workspace: &mut Workspace, out: impl Into<PathBuf>) -> Result<StagedDesign, SimError> {
    stage_with_benches(workspace, out, &[])
}

pub fn stage_with_benches(
    workspace: &mut Workspace,
    out: impl Into<PathBuf>,
    system_verilog_benches: &[PathBuf],
) -> Result<StagedDesign, SimError> {
    stage_with_benches_and_instances(workspace, out, system_verilog_benches, &[])
}

pub(crate) fn stage_with_benches_and_instances(
    workspace: &mut Workspace,
    out: impl Into<PathBuf>,
    system_verilog_benches: &[PathBuf],
    external_instances: &[ExternalLucidInstance],
) -> Result<StagedDesign, SimError> {
    let inouts = workspace
        .top_inout_ports()
        .into_iter()
        .map(|name| format!("top-level inout port '{name}' is not supported"))
        .collect::<Vec<_>>();
    if !inouts.is_empty() {
        return Err(SimError::Build(format!(
            "unsupported for simulation: {}",
            inouts.join("; ")
        )));
    }

    let diagnostics = workspace.diagnostics();
    let error_count = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .count();
    if error_count > 0 {
        return Err(SimError::Build(format!(
            "project has {error_count} error(s); simulation was not started"
        )));
    }

    let inputs = workspace.build_inputs();
    let extra_sv: Vec<(PathBuf, String)> = system_verilog_benches
        .iter()
        .filter_map(|path| {
            fs::read_to_string(path)
                .ok()
                .map(|text| (path.clone(), text))
        })
        .collect();
    let mut translation = workspace.translate_with_extra_sv(
        &TranslateOptions {
            simulation: true,
            external_instances: external_instances.to_vec(),
            ..Default::default()
        },
        &extra_sv,
    );
    let translation_errors = translation
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .count();
    if translation_errors > 0 {
        return Err(SimError::Build(format!(
            "translation has {translation_errors} error(s); simulation was not started"
        )));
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

    let directory = out.into();
    let source_directory = directory.join(SOURCE_DIR);
    reset_directory(&source_directory)?;
    let project_root = workspace
        .project_info()
        .and_then(|info| info.path.parent().map(Path::to_path_buf));
    let mut sources = Vec::new();
    let mut includes = vec![source_directory.clone()];
    let mut include_seen = HashSet::from([source_directory.clone()]);

    for file in &inputs.source_files {
        if file.language == Language::Lucid {
            continue;
        }
        let extension = file
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("sv");
        if file.language == Language::SystemVerilogHeader || is_header_extension(extension) {
            let rel = staged_header_relative_path(&file.path, project_root.as_deref());
            let destination = source_directory.join(rel);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
                if include_seen.insert(parent.to_path_buf()) {
                    includes.push(parent.to_path_buf());
                }
            }
            fs::write(&destination, &file.text)?;
            continue;
        }
        let destination = source_directory.join(staged_name(file.id.0, &file.path, extension));
        fs::write(&destination, &file.text)?;
        sources.push(destination);
    }

    for dir in &inputs.sv_include_dirs {
        let resolved = if dir.is_relative() {
            project_root
                .as_deref()
                .map(|root| root.join(dir))
                .unwrap_or_else(|| dir.clone())
        } else {
            dir.clone()
        };
        if include_seen.insert(resolved.clone()) {
            includes.push(resolved);
        }
    }

    let instances = workspace.instantiated_modules();
    let mut instantiated = instances
        .iter()
        .map(|(name, _, _)| name.clone())
        .collect::<HashSet<_>>();
    let mut primitive_candidates = instantiated.clone();
    let mut unsupported = Vec::new();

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

        let sim_files = select_ip_simulation_sources(&core.name, &core.sim_sources);
        if sim_files.is_empty() {
            unsupported.push(format!(
                "instantiated IP core '{}' has no simulation netlist or RTL sources",
                core.name
            ));
            continue;
        }

        let core_include_dir = source_directory
            .join("include")
            .join(sanitized_core_name(&core.name));
        let mut core_has_headers = false;
        for (source_index, source) in sim_files.iter().enumerate() {
            let extension = source
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("v");
            if is_header_extension(extension) {
                core_has_headers = true;
                fs::create_dir_all(&core_include_dir)?;
                if let Some(file_name) = source.file_name() {
                    let destination = core_include_dir.join(file_name);
                    fs::copy(source, &destination)?;
                    if let Ok(text) = fs::read_to_string(&destination) {
                        collect_identifier_candidates(&text, &mut primitive_candidates);
                    }
                }
                continue;
            }
            let id = (index as u32 + 1) * 100_000 + source_index as u32;
            let destination = source_directory.join(staged_name(id, source, extension));
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(source, &destination)?;
            if let Ok(text) = fs::read_to_string(&destination) {
                collect_identifier_candidates(&text, &mut primitive_candidates);
            }
            sources.push(destination);
        }
        if core_has_headers && include_seen.insert(core_include_dir.clone()) {
            includes.push(core_include_dir);
        }
        instantiated.extend(module_names);
    }

    if !unsupported.is_empty() {
        unsupported.sort();
        unsupported.dedup();
        return Err(SimError::Build(format!(
            "unsupported for simulation: {}",
            unsupported.join("; ")
        )));
    }

    let mut extra_toplevels = Vec::new();
    let candidate_list = primitive_candidates.into_iter().collect::<Vec<_>>();
    for (index, (file_name, text)) in workspace
        .component_library()
        .primitive_models(workspace.board().map(Board::family), &candidate_list)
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

    for generated in &translation.files {
        let destination = source_directory.join(&generated.name);
        fs::write(&destination, &generated.text)?;
        sources.push(destination);
    }
    sources = sv_adapter::order_sv_source_paths(&sources);
    let name_map = translation.name_map_json()?;
    fs::write(source_directory.join("name_map.json"), name_map)?;

    Ok(StagedDesign {
        source_directory,
        sources,
        includes,
        extra_toplevels,
        translation,
    })
}

/// Filters discovered IP files down to compilable Verilog/SystemVerilog sources and headers.
///
/// If a Vivado-generated `<core>_sim_netlist.v` exists alongside un-flattened `sim/` or `rtl/`
/// files, prefer the self-contained netlist (plus any header files) to avoid duplicate module
/// definitions. Otherwise include all non-template HDL sources and headers.
fn select_ip_simulation_sources(core_name: &str, candidates: &[PathBuf]) -> Vec<PathBuf> {
    let hdl_files: Vec<PathBuf> = candidates
        .iter()
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "v" | "sv" | "vh" | "svh")
                })
        })
        .cloned()
        .collect();
    let netlist_name = format!("{core_name}_sim_netlist.v");
    let netlists: Vec<PathBuf> = hdl_files
        .iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(&netlist_name))
        })
        .cloned()
        .collect();
    if !netlists.is_empty() {
        let mut selected = netlists;
        for file in hdl_files {
            if file
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(is_header_extension)
            {
                selected.push(file);
            }
        }
        return selected;
    }
    hdl_files
}

fn is_header_extension(extension: &str) -> bool {
    extension.eq_ignore_ascii_case("vh") || extension.eq_ignore_ascii_case("svh")
}

/// Scans Verilog/SystemVerilog text for identifier tokens so that any Xilinx Unisim or
/// Lattice `SB_*` primitive referenced inside an IP simulation netlist/RTL is discovered
/// and closed over by `ComponentLibrary::primitive_models`.
fn collect_identifier_candidates(text: &str, out: &mut HashSet<String>) {
    for token in
        text.split(|character: char| !(character == '_' || character.is_ascii_alphanumeric()))
    {
        if token.len() >= 2
            && token
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_uppercase())
        {
            out.insert(token.to_owned());
        }
    }
}

fn reset_directory(directory: &Path) -> Result<(), std::io::Error> {
    if directory.exists() {
        fs::remove_dir_all(directory)?;
    }
    fs::create_dir_all(directory)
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_library::ComponentLibrary;
    use alchitry_project::{FileRole, Workspace};

    use super::stage;

    fn temp_dir(label: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "alchitry-sim-stage-{label}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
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
        let directory = temp_dir("primitives");

        let staged = stage(&mut workspace, &directory).unwrap();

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
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn simulation_staging_rejects_top_level_inouts() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("top.luc", "module top (inout io) {}\n", FileRole::Source)
            .unwrap();
        workspace.set_top(Some("top".to_owned()));
        let directory = temp_dir("inout");

        let error = stage(&mut workspace, &directory).unwrap_err();

        assert!(
            error.to_string().contains("top-level inout port 'io'"),
            "{error:?}"
        );
    }

    #[test]
    fn simulation_staging_uses_ip_simulation_netlists_instead_of_stubs() {
        let project_root = temp_dir("simple-ip");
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
        std::fs::write(
            project_root.join("top.luc"),
            "module top (input data, output result) {\n    simple_ip instance (.a(data), .y(result))\n}\n",
        )
        .unwrap();
        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"Simulation IP","top":"top","sourceFiles":[{"file":{"type":"DiskFile","path":"top.luc"}}],"ipCores":[{"name":"simple_core","stub":{"type":"DiskFile","path":"ip/simple_ip.sv"},"files":[{"path":"ip/simple_core.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );

        let staged = stage(&mut workspace, project_root.join("build")).unwrap();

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
        let _ = std::fs::remove_dir_all(project_root);
    }

    #[test]
    fn simulation_staging_supports_clk_wiz_and_mig_ip_cores_with_transitive_primitives() {
        let project_root = temp_dir("mig-and-clk-wiz");
        let clk_dir = project_root.join("cores/clk_wiz_0");
        let mig_rtl_dir = project_root.join("cores/mig_7series_0/user_design/rtl");
        std::fs::create_dir_all(&clk_dir).unwrap();
        std::fs::create_dir_all(&mig_rtl_dir).unwrap();

        std::fs::write(
            clk_dir.join("clk_wiz_0_stub.v"),
            "module clk_wiz_0(input clk_in1, output clk_out1); endmodule\n",
        )
        .unwrap();
        std::fs::write(
            clk_dir.join("clk_wiz_0.xci"),
            r#"{"vlnv":"xilinx.com:ip:clk_wiz:6.0"}"#,
        )
        .unwrap();
        std::fs::write(
            clk_dir.join("clk_wiz_0_sim_netlist.v"),
            "module clk_wiz_0(input clk_in1, output clk_out1); MMCME2_ADV mmcm(); assign clk_out1 = clk_in1; endmodule\n",
        )
        .unwrap();

        let mig_dir = project_root.join("cores/mig_7series_0");
        std::fs::write(
            mig_dir.join("mig_7series_0_stub.v"),
            "module mig_7series_0(input sys_clk_i, output init_calib_complete); endmodule\n",
        )
        .unwrap();
        std::fs::write(
            mig_dir.join("mig_7series_0.xci"),
            r#"{"vlnv":"xilinx.com:ip:mig_7series:4.2"}"#,
        )
        .unwrap();
        std::fs::write(mig_rtl_dir.join("mig_defs.vh"), "`define MIG_READY 1'b1\n").unwrap();
        std::fs::write(
            mig_rtl_dir.join("mig_7series_0.v"),
            "`include \"mig_defs.vh\"\nmodule mig_7series_0(input sys_clk_i, output init_calib_complete); PLLE2_ADV pll(); assign init_calib_complete = `MIG_READY; endmodule\n",
        )
        .unwrap();
        std::fs::write(
            project_root.join("top.luc"),
            "module top (input clk, output ready) {\n    clk_wiz_0 wiz (.clk_in1(clk))\n    mig_7series_0 mig (.sys_clk_i(wiz.clk_out1), .init_calib_complete(ready))\n}\n",
        )
        .unwrap();

        let mut workspace = Workspace::new();
        workspace.load_project(
            project_root.join("project.alp"),
            r#"{"project":{"type":"V1.3","projectName":"MIG Sim","board":"Alchitry Au","top":"top","sourceFiles":[{"file":{"type":"DiskFile","path":"top.luc"}}],"ipCores":[{"name":"clk_wiz_0","stub":{"type":"DiskFile","path":"cores/clk_wiz_0/clk_wiz_0_stub.v"},"files":[{"path":"cores/clk_wiz_0/clk_wiz_0.xci"}]},{"name":"mig_7series_0","stub":{"type":"DiskFile","path":"cores/mig_7series_0/mig_7series_0_stub.v"},"files":[{"path":"cores/mig_7series_0/mig_7series_0.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );

        let staged = stage(&mut workspace, project_root.join("build")).unwrap();

        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("clk_wiz_0_sim_netlist"))
        }));
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("mig_7series_0"))
        }));
        // Transitive Unisim primitives referenced inside IP simulation files are automatically staged.
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("MMCME2_ADV"))
        }));
        assert!(staged.sources.iter().any(|source| {
            source
                .file_name()
                .is_some_and(|name| name.to_string_lossy().contains("PLLE2_ADV"))
        }));
        assert!(staged.extra_toplevels.contains(&"glbl".to_owned()));
        // MIG header directory is included so `include "mig_defs.vh"` resolves.
        assert!(
            staged
                .includes
                .iter()
                .any(|dir| dir.join("mig_defs.vh").is_file()),
            "expected staged include dir containing mig_defs.vh, got {:?}",
            staged.includes
        );

        let _ = std::fs::remove_dir_all(project_root);
    }

    #[test]
    fn stage_refuses_projects_with_syntax_or_semantic_errors() {
        let mut semantic_ws = Workspace::new();
        semantic_ws
            .upsert_file(
                "top.luc",
                "module top (output y) {\n    always {\n        y = undefined_sig\n    }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        semantic_ws.set_top(Some("top".to_owned()));
        let err = stage(&mut semantic_ws, temp_dir("semantic-err")).unwrap_err();
        assert!(err.to_string().contains("error(s)"), "{err:?}");

        let mut syntax_ws = Workspace::new();
        syntax_ws
            .upsert_file("top.luc", "module top (\n", FileRole::Source)
            .unwrap();
        syntax_ws.set_top(Some("top".to_owned()));
        let err = stage(&mut syntax_ws, temp_dir("syntax-err")).unwrap_err();
        assert!(err.to_string().contains("error(s)"), "{err:?}");
    }

    #[test]
    fn stage_errors_for_instantiated_ip_without_sim_sources_but_skips_uninstantiated() {
        let project_root = temp_dir("ip-sim-presence");
        let ip_dir = project_root.join("ip");
        std::fs::create_dir_all(&ip_dir).unwrap();
        std::fs::write(
            ip_dir.join("blackbox.sv"),
            "module blackbox(input logic a, output logic y); endmodule\n",
        )
        .unwrap();
        std::fs::write(
            ip_dir.join("blackbox.xci"),
            r#"{"vlnv":"v:l:blackbox:1.0"}"#,
        )
        .unwrap();

        // Instantiated IP without sim sources -> error.
        std::fs::write(
            project_root.join("used_top.luc"),
            "module top (input a, output y) {\n    blackbox bb (.a(a), .y(y))\n}\n",
        )
        .unwrap();
        let mut used_ws = Workspace::new();
        used_ws.load_project(
            project_root.join("used.alp"),
            r#"{"project":{"type":"V1.3","projectName":"Used IP","top":"top","sourceFiles":[{"file":{"type":"DiskFile","path":"used_top.luc"}}],"ipCores":[{"name":"blackbox","stub":{"type":"DiskFile","path":"ip/blackbox.sv"},"files":[{"path":"ip/blackbox.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );
        let err = stage(&mut used_ws, project_root.join("build_used")).unwrap_err();
        assert!(
            err.to_string()
                .contains("instantiated IP core 'blackbox' has no simulation netlist"),
            "{err:?}"
        );

        // Uninstantiated IP without sim sources -> skipped cleanly.
        std::fs::write(
            project_root.join("unused_top.luc"),
            "module top (input a, output y) {\n    always {\n        y = a\n    }\n}\n",
        )
        .unwrap();
        let mut unused_ws = Workspace::new();
        unused_ws.load_project(
            project_root.join("unused.alp"),
            r#"{"project":{"type":"V1.3","projectName":"Unused IP","top":"top","sourceFiles":[{"file":{"type":"DiskFile","path":"unused_top.luc"}}],"ipCores":[{"name":"blackbox","stub":{"type":"DiskFile","path":"ip/blackbox.sv"},"files":[{"path":"ip/blackbox.xci"}]}]}}"#,
            &ComponentLibrary::default(),
        );
        assert!(stage(&mut unused_ws, project_root.join("build_unused")).is_ok());

        let _ = std::fs::remove_dir_all(project_root);
    }

    #[test]
    fn select_ip_simulation_sources_prefers_sim_netlist_and_filters_non_hdl() {
        let candidates = vec![
            PathBuf::from("ip/my_core.xci"),
            PathBuf::from("ip/my_core.xdc"),
            PathBuf::from("ip/my_core.tcl"),
            PathBuf::from("ip/sim/my_core.v"),
            PathBuf::from("ip/my_core_sim_netlist.v"),
            PathBuf::from("ip/defs.vh"),
            PathBuf::from("ip/types.svh"),
        ];
        let selected = super::select_ip_simulation_sources("my_core", &candidates);
        assert_eq!(
            selected,
            vec![
                PathBuf::from("ip/my_core_sim_netlist.v"),
                PathBuf::from("ip/defs.vh"),
                PathBuf::from("ip/types.svh"),
            ]
        );

        // Without netlist, all HDL sources & headers are kept and non-HDL filtered out.
        let without_netlist = vec![
            PathBuf::from("ip/my_core.xci"),
            PathBuf::from("ip/rtl/a.sv"),
            PathBuf::from("ip/rtl/b.v"),
            PathBuf::from("ip/rtl/c.vh"),
            PathBuf::from("ip/rtl/d.xdc"),
        ];
        assert_eq!(
            super::select_ip_simulation_sources("my_core", &without_netlist),
            vec![
                PathBuf::from("ip/rtl/a.sv"),
                PathBuf::from("ip/rtl/b.v"),
                PathBuf::from("ip/rtl/c.vh"),
            ]
        );
    }

    #[test]
    fn stage_copies_sv_v_sources_and_svh_vh_headers() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file("defs.svh", "`define VAL 1'b1\n", FileRole::Source)
            .unwrap();
        workspace
            .upsert_file("legacy.vh", "`define LEG 1'b0\n", FileRole::Source)
            .unwrap();
        workspace
            .upsert_file(
                "helper.sv",
                "`include \"defs.svh\"\nmodule helper(output logic y); assign y = `VAL; endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "vmod.v",
                "`include \"legacy.vh\"\nmodule vmod(output y); assign y = `LEG; endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "top.luc",
                "module top (output a, output b) {\n    helper h(.y(a))\n    vmod v(.y(b))\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let out = temp_dir("hdl-sources");
        let staged = stage(&mut workspace, &out).unwrap();
        assert!(staged.source_directory.join("defs.svh").is_file());
        assert!(staged.source_directory.join("legacy.vh").is_file());
        assert!(staged.sources.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with("helper.sv"))
        }));
        assert!(staged.sources.iter().any(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with("vmod.v"))
        }));
        // Headers are in source_directory (on include path), not passed as top-level source inputs.
        assert!(
            !staged.sources.iter().any(|p| p
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".svh")
                    || n.to_string_lossy().ends_with(".vh")))
        );
        let _ = std::fs::remove_dir_all(out);
    }

    #[test]
    fn stage_orders_lucid_globals_before_user_sv_sources() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "globals.luc",
                "global Shared { const VAL = 8hAA }\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "helper.sv",
                "module helper(output logic [7:0] y); assign y = 8'hAA; endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "top.luc",
                "module top (output a[8], output b[8]) {\n    helper h(.y(a))\n    always { b = Shared.VAL }\n}\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let out = temp_dir("globals-order");
        let staged = stage(&mut workspace, &out).unwrap();
        assert_eq!(
            staged
                .sources
                .first()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("lucid_globals.sv"),
            "expected lucid_globals.sv first in {:?}",
            staged.sources
        );
        let _ = std::fs::remove_dir_all(out);
    }

    #[test]
    fn stage_preserves_header_subdirectories_without_collisions_and_orders_packages() {
        let mut workspace = Workspace::new();
        workspace
            .upsert_file(
                "source/a/defs.svh",
                "`define A_VAL 1'b1\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "source/b/defs.svh",
                "`define B_VAL 1'b0\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "source/z_base_pkg.sv",
                "package base_pkg; localparam int W = 8; endpackage\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "source/a_mid_pkg.sv",
                "package mid_pkg; import base_pkg::*; localparam int W2 = W; endpackage\n",
                FileRole::Source,
            )
            .unwrap();
        workspace
            .upsert_file(
                "source/00_top.sv",
                "`include \"a/defs.svh\"\n`include \"b/defs.svh\"\nimport mid_pkg::*;\nmodule top(output logic y); assign y = `A_VAL ^ `B_VAL; endmodule\n",
                FileRole::Source,
            )
            .unwrap();
        workspace.set_top(Some("top".to_owned()));

        let out = temp_dir("subdir-headers-and-pkgs");
        let staged = stage(&mut workspace, &out).unwrap();
        assert_eq!(
            std::fs::read_to_string(staged.source_directory.join("a/defs.svh")).unwrap(),
            "`define A_VAL 1'b1\n"
        );
        assert_eq!(
            std::fs::read_to_string(staged.source_directory.join("b/defs.svh")).unwrap(),
            "`define B_VAL 1'b0\n"
        );
        assert!(staged.includes.contains(&staged.source_directory.join("a")));
        assert!(staged.includes.contains(&staged.source_directory.join("b")));

        let pos = |needle: &str| {
            staged
                .sources
                .iter()
                .position(|p| {
                    p.file_name()
                        .is_some_and(|name| name.to_string_lossy().contains(needle))
                })
                .unwrap_or_else(|| panic!("missing {needle} in {:?}", staged.sources))
        };
        assert!(pos("z_base_pkg") < pos("a_mid_pkg"));
        assert!(pos("a_mid_pkg") < pos("00_top"));
        let _ = std::fs::remove_dir_all(out);
    }
}
