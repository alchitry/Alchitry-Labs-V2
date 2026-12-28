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

/// Builds a [`DebugManifest`] from a project's [`DebugConfig`] and [`Board`],
/// applies the `lucid_sv` signal-bubbling & top-level wrapper pass, and writes
/// `debug_manifest.json` (plus `alchitry_debugger.xdc` on Artix-7 JTAG builds)
/// into `build_dir`.
pub fn stage_debug_instrumentation(
    translation: &mut Translation,
    top_module: &str,
    board: Board,
    config: &DebugConfig,
    build_dir: &Path,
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

    let mut manifest_signals = Vec::with_capacity(domain.signals.len());
    let mut tapped_signals = Vec::with_capacity(domain.signals.len());
    let mut lsb = 0u32;
    for sig in &domain.signals {
        let width = sig.width.unwrap_or(1).max(1);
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
        lsb += width;
    }

    let raw_total = lsb.max(1);
    let probe_width = match profile {
        ResolvedDebugProfile::Balanced => raw_total.max(2).next_power_of_two(),
        ResolvedDebugProfile::Full => raw_total.max(2),
        ResolvedDebugProfile::Simple => raw_total,
    };
    let capture_width = match profile {
        ResolvedDebugProfile::Full => config.capture_width.unwrap_or(probe_width).min(probe_width),
        _ => probe_width,
    };
    let ram_width = profile.recommended_ram_width(board.family(), capture_width);
    let ram_depth = config.ram_depth.max(16).next_power_of_two();
    let page_words = match profile {
        ResolvedDebugProfile::Full => config.page_words.clamp(4, ram_depth).next_power_of_two(),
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
        let path = build_dir.join(DEBUG_XDC_FILE);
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
}
