//! Build-time hardware debugger manifest emission, auto-instrumentation helper,
//! and Vivado XDC CDC constraint staging.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_project::{
    DebugConfig, DebugManifest, DebugTransportChoice, ManifestSignal, ResolvedDebugProfile,
};
use lucid_sv::{
    DebugInstrumentSpec, InstrumentProfile, InstrumentTransport, InstrumentedResult, TappedSignal,
    Translation, generate_vivado_debugger_xdc, instrument_translation,
};

/// File name of the build-time debugger manifest written into the build directory.
pub const DEBUG_MANIFEST_FILE: &str = "debug_manifest.json";

/// File name of the generated Vivado CDC constraint file for the hardware debugger.
pub const DEBUG_XDC_FILE: &str = "alchitry_debugger.xdc";

/// Outcome of preparing hardware debugger instrumentation for a build.
#[derive(Clone, Debug)]
pub struct StagedDebugArtifacts {
    pub manifest: DebugManifest,
    pub manifest_path: PathBuf,
    pub xdc_path: Option<PathBuf>,
    pub instrumented: InstrumentedResult,
}

use alchitry_diagnostics::Severity;
use alchitry_library::ComponentLibrary;
use alchitry_project::{CONSTRAINT_DIR, FileRole, Workspace};
use lucid_sv::{
    ExternalLucidInstance, SvFile,
    debug_instrument::{debugger_external_instances, required_debugger_components},
};

fn merge_debugger_components_into_translation(
    translation: &mut Translation,
    board: Board,
    components: &[&str],
    external_instances: Vec<ExternalLucidInstance>,
    library: &ComponentLibrary,
) -> Result<(), String> {
    let mut comp_ws = Workspace::new_empty();
    comp_ws.set_board(Some(board));
    let mut raw_verilog_files: Vec<(String, String)> = Vec::new();

    for &rel_path in components {
        let comp = library
            .find(rel_path)
            .ok_or_else(|| format!("missing built-in debugger component `{rel_path}`"))?;
        if rel_path.ends_with(".v") || rel_path.ends_with(".sv") {
            let file_name = Path::new(rel_path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(rel_path)
                .to_owned();
            raw_verilog_files.push((file_name, comp.text.clone()));
        }
        comp_ws
            .upsert_file(&comp.path, comp.text, FileRole::Source)
            .map_err(|e| format!("failed to load debugger component `{rel_path}`: {e}"))?;
    }

    let diags = comp_ws.diagnostics();
    if let Some(err) = diags.iter().find(|d| d.severity == Severity::Error) {
        return Err(format!(
            "debugger component analysis error [{}]: {}",
            err.code, err.message
        ));
    }
    let comp_tr = comp_ws.translate_with(&lucid_sv::TranslateOptions {
        simulation: false,
        external_instances,
        ..Default::default()
    });
    if let Some(err) = comp_tr
        .diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error)
    {
        return Err(format!(
            "debugger component translation error [{}]: {}",
            err.code, err.message
        ));
    }

    for comp_file in comp_tr.files {
        if comp_file.name == "lucid_globals.sv" {
            if let Some(existing) = translation
                .files
                .iter_mut()
                .find(|f| f.name == "lucid_globals.sv")
            {
                if !existing.text.contains("T_DbgDefs_reg_req")
                    && let Some(pkg_start) = comp_file.text.find('\n')
                    && let Some(comp_end) = comp_file.text.rfind("endpackage")
                    && let Some(exist_end) = existing.text.rfind("endpackage")
                {
                    let body = &comp_file.text[pkg_start + 1..comp_end];
                    existing.text.insert_str(exist_end, body);
                }
            } else {
                translation.files.push(comp_file);
            }
        } else if !translation.files.iter().any(|f| f.name == comp_file.name) {
            translation.files.push(comp_file);
        }
    }

    for (file_name, text) in raw_verilog_files {
        let stem = Path::new(&file_name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&file_name);
        let mod_space = format!("module {stem} ");
        let mod_hash = format!("module {stem}#");
        let mod_paren = format!("module {stem}(");
        let already_present = translation.files.iter().any(|f| {
            f.name == file_name
                || f.text.contains(&mod_space)
                || f.text.contains(&mod_hash)
                || f.text.contains(&mod_paren)
        });
        if !already_present {
            translation.files.push(SvFile {
                name: file_name,
                text,
            });
        }
    }

    Ok(())
}

/// Builds a [`DebugManifest`] from a project's [`DebugConfig`] and [`Board`],
/// translates and merges the required built-in debugger RTL components, applies
/// the `lucid_sv` signal-bubbling & top-level wrapper pass, and writes
/// `debug_manifest.json` (plus `constraint/alchitry_debugger.xdc` on Artix-7
/// JTAG builds) into `build_dir`.
pub fn stage_debug_instrumentation(
    translation: &mut Translation,
    top_module: &str,
    board: Board,
    config: &DebugConfig,
    build_dir: &Path,
) -> Result<Option<StagedDebugArtifacts>, String> {
    stage_debug_instrumentation_with_library(
        translation,
        top_module,
        board,
        config,
        build_dir,
        &ComponentLibrary::default(),
    )
}

pub(crate) fn stage_debug_instrumentation_with_library(
    translation: &mut Translation,
    top_module: &str,
    board: Board,
    config: &DebugConfig,
    build_dir: &Path,
    library: &ComponentLibrary,
) -> Result<Option<StagedDebugArtifacts>, String> {
    if !config.enabled {
        return Ok(None);
    }
    let Some(domain) = config.domains.first() else {
        return Err("hardware debugger is enabled but has no configured probe domains".to_owned());
    };
    if domain.signals.is_empty() {
        return Err("hardware debugger domain has no tapped signals".to_owned());
    }

    let profile = config.profile.resolve_for_board(board);
    let transport = config.transport.resolve_for_board(board);
    if board.family() == FpgaFamily::Ice40 && matches!(transport, DebugTransportChoice::Jtag) {
        return Err(format!(
            "JTAG BSCAN hardware debugger transport is not supported on iCE40 board `{}`",
            board.name()
        ));
    }

    let mut manifest_signals = Vec::with_capacity(domain.signals.len());
    let mut tapped_signals = Vec::with_capacity(domain.signals.len());
    let mut lsb = 0u32;
    for sig in &domain.signals {
        let inferred = sig.width.or_else(|| {
            translation
                .name_map
                .infer_signal_width(top_module, &sig.path)
        });
        let width = inferred.unwrap_or(1).max(1);
        manifest_signals.push(ManifestSignal {
            lucid_path: sig.path.clone(),
            lsb,
            width,
            radix: sig.radix.clone(),
        });
        tapped_signals.push(TappedSignal {
            lucid_path: sig.path.clone(),
            width,
        });
        lsb = lsb
            .checked_add(width)
            .ok_or_else(|| "tapped probe bus width overflow".to_owned())?;
    }

    let raw_total = lsb.max(1);
    let probe_width = match profile {
        ResolvedDebugProfile::Balanced => {
            if raw_total > 128 {
                return Err(format!(
                    "Balanced profile total tapped width ({raw_total}) exceeds maximum 128 bits"
                ));
            }
            raw_total.max(2).next_power_of_two()
        }
        ResolvedDebugProfile::Full => {
            if raw_total > 256 {
                return Err(format!(
                    "Full profile total tapped width ({raw_total}) exceeds maximum 256 bits"
                ));
            }
            raw_total.max(2)
        }
        ResolvedDebugProfile::Simple => {
            if raw_total > 255 {
                return Err(format!(
                    "Simple profile total tapped width ({raw_total}) exceeds maximum 255 bits"
                ));
            }
            raw_total
        }
    };
    let capture_width = match profile {
        ResolvedDebugProfile::Full => config
            .capture_width
            .unwrap_or(probe_width)
            .clamp(1, probe_width.min(128)),
        _ => probe_width,
    };
    let ram_width = profile.recommended_ram_width(board.family(), capture_width);
    let ram_depth = config
        .ram_depth
        .clamp(16, 32_768)
        .next_power_of_two()
        .min(32_768);
    let page_words = match profile {
        ResolvedDebugProfile::Full => {
            let max_pw = ram_depth.min(128);
            config
                .page_words
                .clamp(4, max_pw)
                .next_power_of_two()
                .min(max_pw)
        }
        _ => 0,
    };
    let clock_freq_hz = domain.clock_freq_hz.unwrap_or(100_000_000);

    let schema_hash = DebugManifest::compute_schema_hash(
        profile,
        probe_width,
        capture_width,
        ram_width,
        ram_depth,
        &domain.clock,
        &manifest_signals,
    );

    let inst_profile = match profile {
        ResolvedDebugProfile::Simple => InstrumentProfile::Simple,
        ResolvedDebugProfile::Balanced => InstrumentProfile::Balanced,
        ResolvedDebugProfile::Full => InstrumentProfile::Full,
    };
    let inst_transport = match transport {
        DebugTransportChoice::Auto | DebugTransportChoice::Jtag => InstrumentTransport::Jtag {
            chain: config.jtag_chain.clamp(1, 4),
        },
        DebugTransportChoice::Uart => InstrumentTransport::Uart {
            clk_freq_hz: clock_freq_hz,
            baud: 1_000_000,
        },
        DebugTransportChoice::Spi => InstrumentTransport::Spi,
        DebugTransportChoice::Ft => InstrumentTransport::Ft,
    };

    let spec = DebugInstrumentSpec {
        top_module: top_module.to_owned(),
        clock_lucid: domain.clock.clone(),
        reset_lucid: domain.reset.clone(),
        profile: inst_profile,
        transport: inst_transport,
        capture_width: Some(capture_width),
        ram_width,
        ram_depth,
        page_words,
        schema_hash,
        signals: tapped_signals,
    };

    let required = required_debugger_components(inst_profile, inst_transport);
    let external_instances = debugger_external_instances(&spec, probe_width, capture_width);
    merge_debugger_components_into_translation(
        translation,
        board,
        &required,
        external_instances,
        library,
    )?;

    let instrumented = instrument_translation(translation, &spec)?;

    fs::create_dir_all(build_dir).map_err(|e| format!("failed to create build dir: {e}"))?;
    let manifest = DebugManifest {
        schema_hash,
        board: board.name().to_owned(),
        profile,
        transport,
        probe_width: instrumented.probe_width,
        capture_width: instrumented.capture_width,
        ram_width,
        ram_depth,
        page_words,
        jtag_chain: config.jtag_chain.clamp(1, 4),
        clock_signal: domain.clock.clone(),
        clock_freq_hz,
        signals: manifest_signals,
    };

    let manifest_path = build_dir.join(DEBUG_MANIFEST_FILE);
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| format!("failed to serialize debug manifest: {e}"))?;
    fs::write(&manifest_path, manifest_json)
        .map_err(|e| format!("failed to write {}: {e}", manifest_path.display()))?;

    let xdc_path = if board.family() == FpgaFamily::Artix7
        && matches!(transport, DebugTransportChoice::Jtag)
    {
        let constraint_dir = build_dir.join(CONSTRAINT_DIR);
        fs::create_dir_all(&constraint_dir)
            .map_err(|e| format!("failed to create {}: {e}", constraint_dir.display()))?;
        let path = constraint_dir.join(DEBUG_XDC_FILE);
        fs::write(&path, generate_vivado_debugger_xdc(30.0))
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
        Some(path)
    } else {
        None
    };

    Ok(Some(StagedDebugArtifacts {
        manifest,
        manifest_path,
        xdc_path,
        instrumented,
    }))
}

/// Reads a previously emitted `debug_manifest.json` from `build_dir`.
pub fn load_debug_manifest(build_dir: &Path) -> io::Result<DebugManifest> {
    let text = fs::read_to_string(build_dir.join(DEBUG_MANIFEST_FILE))?;
    serde_json::from_str(&text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchitry_project::{DebugProbeDomain, DebugProbeSignal};
    use lucid_sv::{NameMap, SvFile};

    #[test]
    fn stages_manifest_xdc_and_instrumented_sv_for_artix7_and_ice40() {
        let mut config = DebugConfig {
            enabled: true,
            ..DebugConfig::default()
        };
        config.domains.push(DebugProbeDomain {
            clock: "clk".to_owned(),
            clock_freq_hz: Some(100_000_000),
            reset: Some("rst".to_owned()),
            signals: vec![DebugProbeSignal {
                path: "led".to_owned(),
                width: Some(8),
                radix: Some("hex".to_owned()),
            }],
        });

        let make_translation = || {
            Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    input logic rst,\n    output logic [7:0] led\n);\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        }
        };

        let dir =
            std::env::temp_dir().join(format!("alchitry-debug-build-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        // Artix-7 (Au) -> Auto resolves to Balanced + Jtag + Vivado XDC
        let au_dir = dir.join("au");
        let mut tr_au = make_translation();
        let staged_au =
            stage_debug_instrumentation(&mut tr_au, "alchitry_top", Board::Au, &config, &au_dir)
                .unwrap()
                .expect("expected staged debug artifacts for Au");
        assert_eq!(staged_au.manifest.profile, ResolvedDebugProfile::Balanced);
        assert_eq!(staged_au.manifest.transport, DebugTransportChoice::Jtag);
        assert!(staged_au.xdc_path.as_ref().is_some_and(|p| p.is_file()));
        assert!(staged_au.manifest_path.is_file());
        let reloaded = load_debug_manifest(&au_dir).unwrap();
        assert_eq!(reloaded.schema_hash, staged_au.manifest.schema_hash);
        assert!(tr_au.files[0].text.contains("dbg_core_balanced"));
        assert!(tr_au.files[0].text.contains("dbg_transport_jtag"));

        // iCE40 (Cu) -> Auto resolves to Simple + Uart (no Vivado XDC)
        let cu_dir = dir.join("cu");
        let mut tr_cu = make_translation();
        let staged_cu =
            stage_debug_instrumentation(&mut tr_cu, "alchitry_top", Board::Cu, &config, &cu_dir)
                .unwrap()
                .expect("expected staged debug artifacts for Cu");
        assert_eq!(staged_cu.manifest.profile, ResolvedDebugProfile::Simple);
        assert_eq!(staged_cu.manifest.transport, DebugTransportChoice::Uart);
        assert!(staged_cu.xdc_path.is_none());
        assert!(tr_cu.files[0].text.contains("dbg_core_simple"));
        assert!(tr_cu.files[0].text.contains("dbg_transport_uart"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_omitted_signal_widths_clamps_rom_limits_places_xdc_in_constraint_and_stages_components()
     {
        let mut config = DebugConfig {
            enabled: true,
            profile: alchitry_project::DebugProfileChoice::Full,
            ram_depth: 65_536,
            page_words: 256,
            ..DebugConfig::default()
        };
        config.domains.push(DebugProbeDomain {
            clock: "clk".to_owned(),
            clock_freq_hz: Some(100_000_000),
            reset: Some("rst".to_owned()),
            signals: vec![
                DebugProbeSignal {
                    path: "led".to_owned(),
                    width: None, // must infer 8 from `output logic [7:0] led`!
                    radix: Some("hex".to_owned()),
                },
                DebugProbeSignal {
                    path: "state".to_owned(),
                    width: None, // must infer 4 from `logic [3:0] D_state_q`!
                    radix: None,
                },
            ],
        });

        let mut tr = Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    input logic rst,\n    output logic [7:0] led\n);\n    logic [3:0] D_state_q;\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap {
                modules: vec![lucid_sv::ModuleName {
                    lucid_module: "alchitry_top".into(),
                    lucid_file: "alchitry_top.luc".into(),
                    sv_module: "alchitry_top".into(),
                    sv_file: "alchitry_top.sv".into(),
                    signals: vec![
                        lucid_sv::SignalName {
                            lucid_name: "led".into(),
                            sv_name: "led".into(),
                            kind: "Output".into(),
                            start: 0,
                            end: 0,
                            shape: None,
                            dims: vec![8],
                        },
                        lucid_sv::SignalName {
                            lucid_name: "state.q".into(),
                            sv_name: "D_state_q".into(),
                            kind: "DffQ".into(),
                            start: 0,
                            end: 0,
                            shape: None,
                            dims: vec![4],
                        },
                    ],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                }],
            },
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };

        let dir = std::env::temp_dir().join(format!(
            "alchitry-debug-build-fixes-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        let staged =
            stage_debug_instrumentation(&mut tr, "alchitry_top", Board::PtV2T200, &config, &dir)
                .unwrap()
                .expect("expected staged artifacts");

        assert_eq!(staged.manifest.signals[0].width, 8);
        assert_eq!(staged.manifest.signals[0].lsb, 0);
        assert_eq!(staged.manifest.signals[1].width, 4);
        assert_eq!(staged.manifest.signals[1].lsb, 8);
        assert_eq!(staged.manifest.probe_width, 12);
        assert!(
            staged.manifest.ram_depth <= 32_768,
            "ram_depth {} overflows 16-bit Discovery ROM field",
            staged.manifest.ram_depth
        );
        assert!(
            staged.manifest.page_words <= 128,
            "page_words {} overflows 8-bit Discovery ROM field",
            staged.manifest.page_words
        );
        assert_eq!(
            staged.xdc_path.as_deref(),
            Some(dir.join("constraint").join(DEBUG_XDC_FILE).as_path()),
            "debugger XDC must be placed inside constraint/ so Vivado loads it"
        );
        assert!(
            tr.files.iter().any(|f| f.name == "dbg_core_full.sv"),
            "stage_debug_instrumentation did not translate required Debug RTL components"
        );

        // Explicit JTAG transport on iCE40 (Cu) must be rejected
        let mut bad_jtag_cfg = config.clone();
        bad_jtag_cfg.transport = DebugTransportChoice::Jtag;
        let mut tr_cu = Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    input logic rst,\n    output logic [7:0] led\n);\n    logic [3:0] D_state_q;\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };
        assert!(
            stage_debug_instrumentation(
                &mut tr_cu,
                "alchitry_top",
                Board::Cu,
                &bad_jtag_cfg,
                &dir.join("cu_bad")
            )
            .is_err(),
            "JTAG transport on iCE40 Board::Cu should return an error"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_wires_sidecar_debug_json_into_vivado_tcl_and_freshness() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-debug-prepare-e2e-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let proj_dir = root.join("project");
        let src_dir = proj_dir.join("source");
        let build_dir = proj_dir.join("build");
        fs::create_dir_all(&src_dir).unwrap();

        fs::write(
            src_dir.join("sub_worker.luc"),
            "module sub_worker (\n    input clk,\n    output out[6]\n) {\n    .clk(clk) {\n        dff sub_cnt[6](#INIT(0))\n    }\n    always {\n        sub_cnt.d = sub_cnt.q + 1\n        out = sub_cnt.q\n    }\n}\n",
        )
        .unwrap();
        fs::write(
            src_dir.join("alchitry_top.luc"),
            "module alchitry_top (\n    input clk,\n    input rst_n,\n    output led[8]\n) {\n    struct pkt {\n        hdr[4],\n        payload[8]\n    }\n    .clk(clk) {\n        dff ctr[8](#INIT(0))\n        dff bank[2][4](#INIT({4d0, 4d0}))\n        dff cur_pkt<pkt>\n        sub_worker worker\n    }\n    always {\n        ctr.d = ctr.q + 1\n        bank.d = {ctr.q[7:4], ctr.q[3:0]}\n        cur_pkt.d.hdr = ctr.q[3:0]\n        cur_pkt.d.payload = ctr.q\n        led = ctr.q ^ c{2b0, worker.out}\n    }\n}\n",
        )
        .unwrap();

        let alp_path = proj_dir.join("demo.alp");
        let alp_text = serde_json::json!({
            "project": {
                "type": "V1.3",
                "projectName": "Demo",
                "board": "Alchitry Au",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true },
                    { "file": { "type": "DiskFile", "path": "source/sub_worker.luc" } }
                ],
                "constraintFiles": []
            }
        })
        .to_string();
        fs::write(&alp_path, &alp_text).unwrap();

        let mut cfg = DebugConfig {
            enabled: true,
            ..DebugConfig::default()
        };
        cfg.domains.push(DebugProbeDomain {
            clock: "clk".to_owned(),
            reset: None,
            clock_freq_hz: Some(100_000_000),
            signals: vec![
                DebugProbeSignal {
                    path: "ctr".to_owned(), // DFF shorthand -> 8
                    width: None,
                    radix: Some("unsigned".to_owned()),
                },
                DebugProbeSignal {
                    path: "bank[1]".to_owned(), // 2D array indexed -> 4
                    width: None,
                    radix: None,
                },
                DebugProbeSignal {
                    path: "ctr.q[3:1]".to_owned(), // explicit bit slice -> 3
                    width: None,
                    radix: None,
                },
                DebugProbeSignal {
                    path: "cur_pkt".to_owned(), // struct (4 + 8) -> 12
                    width: None,
                    radix: None,
                },
                DebugProbeSignal {
                    path: "worker.sub_cnt".to_owned(), // child instance DFF -> 6
                    width: None,
                    radix: None,
                },
            ],
        });
        cfg.save_sidecar(&alp_path).unwrap();

        let mut ws = Workspace::new_empty();
        ws.load_project(&alp_path, alp_text, &ComponentLibrary::default());

        let prepared = crate::prepare(&mut ws, &build_dir).unwrap();
        let tcl = fs::read_to_string(&prepared.script).unwrap();
        assert!(
            tcl.contains(DEBUG_XDC_FILE),
            "Vivado project.tcl did not read_xdc {DEBUG_XDC_FILE}:\n{tcl}"
        );
        assert!(
            prepared
                .source_directory
                .join("dbg_core_balanced.sv")
                .is_file()
        );
        assert!(
            prepared
                .source_directory
                .join("dbg_transport_jtag.sv")
                .is_file()
        );
        assert!(prepared.source_directory.join("lucid_globals.sv").is_file());
        assert!(prepared.source_directory.join("bscane2.v").is_file());
        let manifest = load_debug_manifest(&build_dir).unwrap();
        assert_eq!(manifest.signals[0].width, 8);
        assert_eq!(manifest.signals[1].width, 4);
        assert_eq!(manifest.signals[2].width, 3);
        assert_eq!(manifest.signals[3].width, 12);
        assert_eq!(manifest.signals[4].width, 6);

        let sanitized = crate::xray::sanitize_xdc(&generate_vivado_debugger_xdc(30.0));
        assert!(
            sanitized.trim().is_empty(),
            "nextpnr-xilinx sanitize_xdc should strip Vivado hierarchical CDC constraints, got:\n{sanitized}"
        );

        // Verify bitstream_status detects debug.json removal
        std::thread::sleep(std::time::Duration::from_millis(15));
        let bit_path = crate::board_bitstream_path(&build_dir, Board::Au);
        fs::write(&bit_path, b"dummy").unwrap();
        let info = ws.project_info().unwrap().clone();
        assert_eq!(
            crate::bitstream_status(&info, &build_dir),
            crate::BitstreamStatus::Fresh
        );
        fs::remove_file(DebugConfig::sidecar_path(&alp_path)).unwrap();
        assert_eq!(
            crate::bitstream_status(&info, &build_dir),
            crate::BitstreamStatus::Stale
        );

        let _ = fs::remove_dir_all(&root);
    }
}
