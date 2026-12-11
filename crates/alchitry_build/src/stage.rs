use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use alchitry_boards::FpgaFamily;
use alchitry_constraints::{to_pcf, to_sdc, to_xdc};
use alchitry_diagnostics::Severity;
use alchitry_project::{Language, Workspace};

use crate::{BuildError, PreparedBuild, StageTarget, StagedSources, scripts};

pub(crate) fn prepare(
    workspace: &mut Workspace,
    directory: impl AsRef<Path>,
) -> Result<PreparedBuild, BuildError> {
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
    let constraint_directory = directory.join("constraint");
    fs::create_dir_all(&constraint_directory)?;
    let mut source_list = staged.sources;

    let mut xci_files = Vec::new();
    let cores_directory = directory.join("cores");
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
            to_xdc(&constraint_set, board.spi_bus_width()),
        )?;
    } else {
        fs::write(
            constraint_directory.join("alchitry.pcf"),
            to_pcf(&constraint_set, &top_ports),
        )?;
        fs::write(
            constraint_directory.join("alchitry.sdc"),
            to_sdc(&constraint_set),
        )?;
    }
    for file in &inputs.constraint_files {
        if let Language::NativeConstraint(_) = file.language {
            let extension = file
                .path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or("sdc");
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
        let script = directory.join("iCEcube2_flow.tcl");
        fs::write(
            directory.join("alchitry_syn.prj"),
            scripts::icecube_project(board, &sv_top, &source_list, &constraint_directory),
        )?;
        fs::write(
            &script,
            scripts::icecube_script(board, &sv_top, &directory, &constraint_directory),
        )?;
        script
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
    let source_directory = directory.join("source");
    fs::create_dir_all(&source_directory)?;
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
    Ok(Some(staged))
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
    use std::path::PathBuf;

    use alchitry_boards::Board;
    use alchitry_project::{FileRole, Workspace};

    use super::{prepare, stage_sources};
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
        assert!(
            script.contains(&format!("read_ip [list {{{}}}]", staged_xci.display())),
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
}
