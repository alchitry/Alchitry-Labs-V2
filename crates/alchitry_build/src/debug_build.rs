//! Build-time hardware debugger manifest emission, auto-instrumentation helper,
//! and Vivado XDC CDC constraint staging.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use alchitry_boards::{Board, FpgaFamily};
use alchitry_project::{
    DebugConfig, DebugManifest, DebugRleMode, DebugTransportChoice, DebuggerGeometry,
    FlexibleBufferMode, ManifestSignal,
};
use lucid_sv::{
    DebugInstrumentSpec, InstrumentFlexBuffer, InstrumentRleMode, InstrumentTransport,
    InstrumentedResult, TappedSignal, Translation,
    debug_instrument::{
        debugger_external_instances, required_debugger_components,
        resolve_sv_signal_in_module_with_sv,
    },
    generate_vivado_debugger_xdc,
};
use sv_adapter::{
    StagedSvFile, SvInstrumentPlanSpec, SvSource, SvTapRequest, SvTopGlueContext,
    apply_sv_instrumentation, extract_module_names, plan_sv_instrumentation,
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
use lucid_sv::{ExternalLucidInstance, SvFile};

fn merge_debugger_components_into_translation(
    translation: &mut Translation,
    staged_sv_files: &[StagedSvFile],
    board: Board,
    components: &[&str],
    external_instances: Vec<ExternalLucidInstance>,
    library: &ComponentLibrary,
) -> Result<(), String> {
    use std::collections::{HashMap, HashSet};
    use std::sync::{Mutex, OnceLock};

    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct DebugCompCacheKey {
        family: FpgaFamily,
        sources: Vec<(String, String)>,
        external_instances: Vec<(String, Vec<(String, String)>)>,
    }

    static CACHE: OnceLock<Mutex<HashMap<DebugCompCacheKey, Vec<SvFile>>>> = OnceLock::new();

    let mut raw_verilog_files: Vec<(String, String)> = Vec::new();
    let mut loaded_sources: Vec<(String, String)> = Vec::with_capacity(components.len());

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
        loaded_sources.push((comp.path, comp.text));
    }

    let cache_key = DebugCompCacheKey {
        family: board.family(),
        sources: loaded_sources.clone(),
        external_instances: external_instances
            .iter()
            .map(|inst| {
                let mut params: Vec<(String, String)> = inst
                    .params
                    .iter()
                    .map(|(k, v)| (k.clone(), format!("{v:?}")))
                    .collect();
                params.sort();
                (inst.module.clone(), params)
            })
            .collect(),
    };

    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let comp_files = if let Some(cached) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_key)
        .cloned()
    {
        cached
    } else {
        let mut comp_ws = Workspace::new_empty();
        comp_ws.set_board(Some(board));
        for (path, text) in loaded_sources {
            comp_ws
                .upsert_file(&path, text, FileRole::Source)
                .map_err(|e| format!("failed to load debugger component `{path}`: {e}"))?;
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
        cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(cache_key, comp_tr.files.clone());
        comp_tr.files
    };

    for comp_file in comp_files {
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

    let mut existing_modules: HashSet<String> = HashSet::new();
    for f in &translation.files {
        existing_modules.extend(extract_module_names(Path::new(&f.name), &f.text));
    }
    for f in staged_sv_files {
        existing_modules.extend(extract_module_names(&f.path, &f.text));
    }

    for (file_name, text) in raw_verilog_files {
        let comp_mods = extract_module_names(Path::new(&file_name), &text);
        let already_present = translation.files.iter().any(|f| f.name == file_name)
            || staged_sv_files.iter().any(|f| f.staged_name == file_name)
            || (!comp_mods.is_empty() && comp_mods.iter().all(|m| existing_modules.contains(m)));
        if !already_present {
            existing_modules.extend(comp_mods);
            translation.files.push(SvFile {
                name: file_name,
                text,
            });
        }
    }

    Ok(())
}

/// Looks up the constrained frequency (in Hz) for `clock_signal` from the project's
/// parsed constraint set (e.g. `pin clk CLOCK FREQUENCY(100MHz)` in ACF).
pub fn resolve_clock_freq_from_constraints(
    clock_signal: &str,
    constraints: &alchitry_constraints::ConstraintSet,
) -> Option<u64> {
    constraints.pins.iter().find_map(|pin| {
        let matches = pin.port.to_string() == clock_signal
            || pin.resolved_port.as_deref() == Some(clock_signal);
        if !matches {
            return None;
        }
        pin.attributes
            .frequency_hz
            .as_ref()
            .map(|f| f.value)
            .filter(|&hz| hz > 0)
    })
}

/// Looks up the constrained frequency (in Hz) for `clock_signal`, checking ACF
/// `FREQUENCY(...)` constraints first and falling back to native `.xdc`/`.sdc`
/// `create_clock -period <ns>` constraints when no ACF clock matches.
pub fn resolve_clock_freq_from_constraints_and_native(
    clock_signal: &str,
    constraints: &alchitry_constraints::ConstraintSet,
    native_clocks: &[alchitry_constraints::NativeClockConstraint],
) -> Option<u64> {
    if let Some(hz) = resolve_clock_freq_from_constraints(clock_signal, constraints) {
        return Some(hz);
    }
    let trimmed = clock_signal.trim();
    if trimmed.is_empty() {
        return None;
    }
    native_clocks
        .iter()
        .find(|clock| clock.port == trimmed && clock.frequency_hz > 0)
        .or_else(|| {
            native_clocks.iter().find(|clock| {
                clock.clock_name.as_deref() == Some(trimmed) && clock.frequency_hz > 0
            })
        })
        .map(|clock| clock.frequency_hz)
}

/// If `build_dir/debug_manifest.json` exists with an unknown `clock_freq_hz`, attempts
/// to resolve its clock period from the post-build [`crate::TimingSummary`] (covering
/// PLL / Clocking Wizard generated clocks not directly constrained in ACF) and updates
/// the manifest on disk.
pub(crate) fn update_manifest_clock_freq_from_timing(
    build_dir: &Path,
    timing: &crate::TimingSummary,
) {
    let manifest_path = build_dir.join(DEBUG_MANIFEST_FILE);
    let Ok(mut manifest) = load_debug_manifest(build_dir) else {
        return;
    };
    if manifest.clock_freq_hz.is_some_and(|hz| hz > 0) {
        return;
    }
    let Some(freq_hz) = resolve_clock_freq_from_timing(&manifest.clock_signal, timing) else {
        return;
    };
    manifest.clock_freq_hz = Some(freq_hz);
    if let Ok(json) = serde_json::to_string_pretty(&manifest) {
        let _ = fs::write(&manifest_path, json);
    }
}

/// Resolves the frequency (in Hz) of `clock_signal` from a post-build [`crate::TimingSummary`]
/// (covering PLL / Clocking Wizard generated clocks and native XDC/SDC clocks).
pub fn resolve_clock_freq_from_timing(
    clock_signal: &str,
    timing: &crate::TimingSummary,
) -> Option<u64> {
    let target_full = clock_signal.trim().to_ascii_lowercase();
    if target_full.is_empty() {
        return None;
    }
    let target_slash = target_full.replace('.', "/");

    let clock_to_hz = |period_ns: Option<f64>| -> Option<u64> {
        let p = period_ns.filter(|p| p.is_finite() && *p > 0.0)?;
        let hz = (1_000_000_000.0 / p).round() as u64;
        (hz > 0).then_some(hz)
    };

    // Resolves a candidate list of clock frequencies for a single matching tier.
    // Returns `Some(Some(hz))` when all matching clocks agree on one frequency,
    // `Some(None)` when multiple matching clocks disagree (ambiguous — stop searching),
    // or `None` when no clocks matched this tier.
    let resolve_tier = |predicate: &dyn Fn(&str) -> bool| -> Option<Option<u64>> {
        let mut matched_hz: Option<u64> = None;
        let mut any_match = false;
        for clk in &timing.clocks {
            let norm = clk.name.trim().to_ascii_lowercase().replace('.', "/");
            if norm == "alchitry_dbg_tck" || norm.ends_with("/alchitry_dbg_tck") {
                continue;
            }
            if !predicate(&norm) {
                continue;
            }
            let Some(hz) = clock_to_hz(clk.period_ns) else {
                continue;
            };
            if let Some(prev) = matched_hz {
                if prev != hz {
                    return Some(None);
                }
            } else {
                matched_hz = Some(hz);
                any_match = true;
            }
        }
        any_match.then_some(matched_hz)
    };

    // 1. Exact full-path match (normalizing `.` and `/` hierarchy separators)
    if let Some(res) = resolve_tier(&|norm| norm == target_slash) {
        return res;
    }

    // 2. Full-path suffix match under an enclosing hierarchy (e.g. `top/u_pll/clk_25m`)
    let slash_full = format!("/{target_slash}");
    if let Some(res) = resolve_tier(&|norm| norm.ends_with(&slash_full)) {
        return res;
    }

    // 3. For hierarchical targets (e.g. `u_pll.clk_25m` whose wrapper adds an `inst/` level
    //    like `u_pll/inst/clk_25m` or `top/u_pll/inst/clk_25m`), require BOTH the leaf name
    //    and the target's parent hierarchy to match on `/` boundaries. Never fall back to
    //    bare leaf matching so `reset_cond.clk` won't silently bind to top-level `clk` and
    //    `pll_c.clk_out1` won't bind to an unrelated `pll_a/clk_out1`.
    if let Some((target_parent, target_leaf)) = target_slash.rsplit_once('/') {
        let slash_leaf = format!("/{target_leaf}");
        let parent_prefix = format!("{target_parent}/");
        let slash_parent_slash = format!("/{target_parent}/");
        let slash_parent = format!("/{target_parent}");
        if let Some(res) = resolve_tier(&|norm| {
            let Some(norm_parent) = norm.strip_suffix(&slash_leaf) else {
                return false;
            };
            norm_parent == target_parent
                || norm_parent.ends_with(&slash_parent)
                || norm_parent.starts_with(&parent_prefix)
                || norm_parent.contains(&slash_parent_slash)
        }) {
            return res;
        }
    }

    None
}

/// Builds a [`DebugManifest`] from a project's [`DebugConfig`] and [`Board`],
/// translates and merges the required built-in debugger RTL components, applies
/// the unified AST-based SV/Lucid signal-bubbling & top-level wrapper pass, and
/// writes `debug_manifest.json` (plus `constraint/alchitry_debugger.xdc` on
/// Artix-7 JTAG builds) into `build_dir`.
pub fn stage_debug_instrumentation(
    translation: &mut Translation,
    top_module: &str,
    board: Board,
    config: &DebugConfig,
    build_dir: &Path,
) -> Result<Option<StagedDebugArtifacts>, String> {
    let fallback_freq_hz = config.domains.first().and_then(|d| d.clock_freq_hz);
    let mut extra_sv = Vec::new();
    stage_debug_instrumentation_with_library(
        translation,
        &mut extra_sv,
        &[],
        top_module,
        board,
        config,
        build_dir,
        &ComponentLibrary::default(),
        fallback_freq_hz,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_debug_instrumentation_with_library(
    translation: &mut Translation,
    staged_sv_files: &mut [StagedSvFile],
    staged_sv_headers: &[SvSource],
    top_module: &str,
    board: Board,
    config: &DebugConfig,
    build_dir: &Path,
    library: &ComponentLibrary,
    resolved_clock_freq_hz: Option<u64>,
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

    let transport = config.transport.resolve_for_board(board);
    if board.family() == FpgaFamily::Ice40 && matches!(transport, DebugTransportChoice::Jtag) {
        return Err(format!(
            "JTAG BSCAN hardware debugger transport is not supported on iCE40 board `{}`",
            board.name()
        ));
    }
    if matches!(transport, DebugTransportChoice::Ft) {
        return Err(
            "FT600/FT601 (Ft/Ft+) hardware debugger transport is not implemented yet; use JTAG or SPI"
                .to_owned(),
        );
    }

    // Build unified staged SV pool: [0..user_sv_len) are user/library SV files,
    // [user_sv_len..) are Lucid-generated SV files from `translation.files`.
    let user_sv_len = staged_sv_files.len();
    let mut unified_files: Vec<StagedSvFile> =
        Vec::with_capacity(user_sv_len + translation.files.len());
    unified_files.extend(staged_sv_files.iter().cloned());
    for tr_file in &translation.files {
        unified_files.push(StagedSvFile {
            staged_name: tr_file.name.clone(),
            path: PathBuf::from(&tr_file.name),
            text: tr_file.text.clone(),
        });
    }

    // Map Lucid/HLS module local names via `translation.name_map`, leaving native SV modules untouched.
    let lucid_mods: std::collections::HashSet<&str> = translation
        .name_map
        .modules
        .iter()
        .map(|m| m.sv_module.as_str())
        .collect();
    let lucid_resolver = |sv_module: &str, local_path: &str| -> Option<String> {
        if !lucid_mods.contains(sv_module) {
            return None;
        }
        Some(resolve_sv_signal_in_module_with_sv(
            &translation.name_map,
            sv_module,
            None,
            local_path,
        ))
    };

    let plan_spec = SvInstrumentPlanSpec {
        top_module: top_module.to_owned(),
        clock_path: domain.clock.clone(),
        reset_path: domain.reset.clone(),
        signals: domain
            .signals
            .iter()
            .map(|sig| SvTapRequest {
                path: sig.path.clone(),
                explicit_width: sig.width,
            })
            .collect(),
    };

    let plan = plan_sv_instrumentation(
        &unified_files,
        staged_sv_headers,
        &plan_spec,
        &lucid_resolver,
    )?;

    let mut manifest_signals = Vec::with_capacity(domain.signals.len());
    let mut tapped_signals = Vec::with_capacity(domain.signals.len());
    let mut lsb = 0u32;
    for (sig, resolved) in domain.signals.iter().zip(&plan.resolved_signals) {
        let width = resolved.width.max(1);
        let radix = sig
            .radix
            .clone()
            .or_else(|| resolved.signed.then(|| "signed".to_owned()));
        manifest_signals.push(ManifestSignal {
            lucid_path: sig.path.clone(),
            lsb,
            width,
            radix,
            triggerable: sig.triggerable,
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
    let trigger_width: u32 = manifest_signals
        .iter()
        .filter(|s| s.triggerable)
        .map(|s| s.width)
        .sum();
    let features = config.features();
    let geom = DebuggerGeometry::resolve_with_options(
        board,
        raw_total,
        trigger_width,
        config.capture_width,
        config.ram_depth,
        config.page_words,
        config.flex_buffer,
        config.rle_mode,
        features,
    )?;
    let clock_freq_hz = resolved_clock_freq_hz.filter(|&hz| hz > 0);

    let schema_hash = DebugManifest::compute_schema_hash(
        geom.flex_buffer,
        geom.rle_mode,
        geom.probe_width,
        geom.capture_width,
        geom.trigger_width,
        geom.ram_width,
        geom.ram_depth,
        geom.page_words,
        geom.capabilities,
        &domain.clock,
        &manifest_signals,
    );

    let inst_flex = match geom.flex_buffer {
        FlexibleBufferMode::None => InstrumentFlexBuffer::None,
        FlexibleBufferMode::PowerOfTwo => InstrumentFlexBuffer::PowerOfTwo,
        FlexibleBufferMode::ByteExact => InstrumentFlexBuffer::ByteExact,
    };
    let inst_rle = match geom.rle_mode {
        DebugRleMode::Off => InstrumentRleMode::Off,
        DebugRleMode::Word => InstrumentRleMode::Word,
        DebugRleMode::Byte => InstrumentRleMode::Byte,
    };
    let inst_transport = match transport {
        DebugTransportChoice::Auto | DebugTransportChoice::Jtag => InstrumentTransport::Jtag {
            chain: config.jtag_chain.clamp(1, 4),
        },
        DebugTransportChoice::Spi => InstrumentTransport::Spi,
        DebugTransportChoice::Ft => InstrumentTransport::Ft,
    };

    let spec = DebugInstrumentSpec {
        top_module: top_module.to_owned(),
        clock_lucid: domain.clock.clone(),
        reset_lucid: domain.reset.clone(),
        flex_buffer: inst_flex,
        rle_mode: inst_rle,
        transport: inst_transport,
        probe_width: geom.probe_width,
        capture_width: geom.capture_width,
        trigger_width: geom.trigger_width,
        ram_width: geom.ram_width,
        ram_depth: geom.ram_depth,
        page_words: geom.page_words,
        tag_width: geom.tag_width,
        capabilities: geom.capabilities,
        enable_streaming: geom.has_streaming(),
        enable_decimation: geom.has_decimation(),
        enable_holdoff: geom.has_holdoff(),
        schema_hash,
        signals: tapped_signals,
    };

    let required =
        required_debugger_components(inst_flex, inst_rle, inst_transport, geom.trigger_width > 0);
    let external_instances = debugger_external_instances(&spec);
    merge_debugger_components_into_translation(
        translation,
        staged_sv_files,
        board,
        &required,
        external_instances,
        library,
    )?;

    let has_dbg_globals = translation
        .files
        .iter()
        .any(|f| f.name == "lucid_globals.sv" && f.text.contains("T_DbgDefs_reg_req"));

    let build_top_glue = |ctx: &SvTopGlueContext<'_>| -> Result<String, String> {
        Ok(emit_composable_debugger_glue(
            ctx,
            &geom,
            &manifest_signals,
            inst_transport,
            raw_total,
            schema_hash,
            has_dbg_globals,
        ))
    };

    apply_sv_instrumentation(&mut unified_files, &plan, &build_top_glue)?;

    let injected_spi_ports = if matches!(inst_transport, InstrumentTransport::Spi) {
        inject_top_spi_ports(&mut unified_files, top_module)
    } else {
        Vec::new()
    };

    // Write mutated texts back to `staged_sv_files` and `translation.files`.
    for (dst, src) in staged_sv_files
        .iter_mut()
        .zip(unified_files.iter().take(user_sv_len))
    {
        dst.text = src.text.clone();
    }
    for src in unified_files.iter().skip(user_sv_len) {
        if let Some(dst) = translation
            .files
            .iter_mut()
            .find(|f| f.name == src.staged_name)
        {
            dst.text = src.text.clone();
        }
    }

    let instrumented = InstrumentedResult {
        probe_width: geom.probe_width,
        capture_width: geom.capture_width,
        required_components: required,
    };

    fs::create_dir_all(build_dir).map_err(|e| format!("failed to create build dir: {e}"))?;
    let manifest = DebugManifest {
        schema_hash,
        board: board.name().to_owned(),
        flex_buffer: geom.flex_buffer,
        rle_mode: geom.rle_mode,
        transport,
        probe_width: geom.probe_width,
        capture_width: geom.capture_width,
        trigger_width: geom.trigger_width,
        ram_width: geom.ram_width,
        ram_depth: geom.ram_depth,
        page_words: geom.page_words,
        capabilities: geom.capabilities,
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

    if matches!(transport, DebugTransportChoice::Spi) && !injected_spi_ports.is_empty() {
        write_spi_debug_pin_constraints(board, build_dir, &injected_spi_ports)?;
    }

    Ok(Some(StagedDebugArtifacts {
        manifest,
        manifest_path,
        xdc_path,
        instrumented,
    }))
}

const SPI_DEBUG_PORTS: &[(&str, &str)] = &[
    ("input wire", "dbg_sck"),
    ("input wire", "dbg_mosi"),
    ("output wire", "dbg_miso"),
    ("input wire", "dbg_cs_n"),
];

/// Appends any missing `dbg_sck`/`dbg_mosi`/`dbg_miso`/`dbg_cs_n` ports to `top_module`'s
/// ANSI port list so `dbg_transport_spi` connects to real top-level pins instead of implicit wires.
fn inject_top_spi_ports(files: &mut [StagedSvFile], top_module: &str) -> Vec<&'static str> {
    let header_needle = format!("module {top_module}");
    for file in files.iter_mut() {
        let Some(mod_pos) = find_module_decl(&file.text, &header_needle, top_module) else {
            continue;
        };
        let rest = &file.text[mod_pos..];
        let Some(semi_rel) = rest.find(';') else {
            continue;
        };
        let header = &rest[..semi_rel];
        // Skip optional `#(...)` parameter list to locate the `(...)` port list.
        let mut scan = header_needle.len();
        let bytes = header.as_bytes();
        while scan < bytes.len() && bytes[scan].is_ascii_whitespace() {
            scan += 1;
        }
        if scan < bytes.len() && bytes[scan] == b'#' {
            if let Some(rel_open) = header[scan..].find('(') {
                if let Some(rel_close) = find_matching_paren(header, scan + rel_open) {
                    scan = rel_close + 1;
                } else {
                    continue;
                }
            } else {
                continue;
            }
        }
        let Some(open_rel) = header[scan..].find('(') else {
            continue;
        };
        let open_idx = scan + open_rel;
        let Some(close_idx) = find_matching_paren(header, open_idx) else {
            continue;
        };
        let port_body = &header[open_idx + 1..close_idx];
        let missing: Vec<(&'static str, &'static str)> = SPI_DEBUG_PORTS
            .iter()
            .copied()
            .filter(|(_, name)| !contains_ident(port_body, name))
            .collect();
        if missing.is_empty() {
            return Vec::new();
        }
        let trimmed = port_body.trim();
        let needs_leading_comma = !trimmed.is_empty() && !trimmed.ends_with(',');
        let mut insertion = String::new();
        for (i, (dir, name)) in missing.iter().enumerate() {
            if (i == 0 && needs_leading_comma) || i > 0 {
                insertion.push(',');
            }
            insertion.push_str(&format!("\n    {dir} {name}"));
        }
        insertion.push('\n');
        let insert_at = mod_pos + close_idx;
        file.text.insert_str(insert_at, &insertion);
        return missing.into_iter().map(|(_, name)| name).collect();
    }
    Vec::new()
}

fn find_module_decl(text: &str, needle: &str, top_module: &str) -> Option<usize> {
    if top_module.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i..].starts_with(needle.as_bytes()) {
            let before_ok =
                i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_');
            let after = i + needle.len();
            let after_ok = after >= bytes.len()
                || (!bytes[after].is_ascii_alphanumeric() && bytes[after] != b'_');
            if before_ok && after_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn find_matching_paren(text: &str, open_idx: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (rel, b) in text[open_idx..].bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(open_idx + rel);
                }
            }
            _ => {}
        }
    }
    None
}

fn contains_ident(haystack: &str, ident: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(ident) {
        let idx = start + rel;
        let before_ok = idx == 0
            || (!haystack.as_bytes()[idx - 1].is_ascii_alphanumeric()
                && haystack.as_bytes()[idx - 1] != b'_');
        let after = idx + ident.len();
        let after_ok = after >= haystack.len()
            || (!haystack.as_bytes()[after].is_ascii_alphanumeric()
                && haystack.as_bytes()[after] != b'_');
        if before_ok && after_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

fn write_spi_debug_pin_constraints(
    board: Board,
    build_dir: &Path,
    injected_ports: &[&str],
) -> Result<(), String> {
    let constraint_dir = build_dir.join(CONSTRAINT_DIR);
    fs::create_dir_all(&constraint_dir)
        .map_err(|e| format!("failed to create {}: {e}", constraint_dir.display()))?;
    let converter = board.converters().first().copied();
    match board.family() {
        FpgaFamily::Ice40 => {
            let mappings = [
                ("dbg_sck", "SPI_SCK"),
                ("dbg_mosi", "SPI_MOSI"),
                ("dbg_miso", "SPI_MISO"),
                ("dbg_cs_n", "SPI_SS"),
            ];
            let mut pcf = String::from("# Auto-generated Alchitry hardware debugger SPI pins\n");
            let mut any = false;
            for (port, board_pin_name) in mappings {
                if injected_ports.contains(&port)
                    && let Some(pin) = converter.and_then(|c| c.pin(board_pin_name))
                {
                    pcf.push_str(&format!("set_io {port} {}\n", pin.fpga_pin));
                    any = true;
                }
            }
            if any {
                let path = constraint_dir.join("alchitry_debug_spi.pcf");
                fs::write(&path, pcf)
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            }
        }
        FpgaFamily::Artix7 => {
            let mappings = [
                ("dbg_sck", "SPI_SCK"),
                ("dbg_mosi", "SPI_D0"),
                ("dbg_miso", "SPI_D1"),
                ("dbg_cs_n", "SPI_SS"),
            ];
            let mut xdc = String::from("# Auto-generated Alchitry hardware debugger SPI pins\n");
            let mut any = false;
            for (port, board_pin_name) in mappings {
                if injected_ports.contains(&port)
                    && let Some(pin) = converter.and_then(|c| c.pin(board_pin_name))
                {
                    xdc.push_str(&format!(
                        "set_property PACKAGE_PIN {} [get_ports {{{port}}}]\n\
                         set_property IOSTANDARD LVCMOS33 [get_ports {{{port}}}]\n",
                        pin.fpga_pin
                    ));
                    any = true;
                }
            }
            if any {
                let path = constraint_dir.join("alchitry_debug_spi.xdc");
                fs::write(&path, xdc)
                    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
            }
        }
    }
    Ok(())
}

/// Emits composable SystemVerilog/Verilog top-level glue wiring only the stages
/// required by `geom` and `transport` (zero monolithic `dbg_core_*` wrappers).
fn emit_composable_debugger_glue(
    ctx: &SvTopGlueContext<'_>,
    geom: &DebuggerGeometry,
    manifest_signals: &[ManifestSignal],
    transport: InstrumentTransport,
    raw_total: u32,
    schema_hash: u64,
    has_dbg_globals: bool,
) -> String {
    use std::fmt::Write as _;

    let pw = geom.probe_width;
    let cw = geom.capture_width;
    let tw = geom.trigger_width;
    let rw = geom.ram_width;
    let rd = geom.ram_depth;
    let page_words = geom.page_words;
    let tag_width = geom.tag_width;
    let caps = geom.capabilities;
    let has_flex = u32::from(geom.has_flex_buffer());
    let en_stream = u32::from(geom.has_streaming());
    let en_decim = u32::from(geom.has_decimation());
    let en_holdoff = u32::from(geom.has_holdoff());
    let hash_lo = (schema_hash & 0xFFFF_FFFF) as u32;
    let hash_hi = ((schema_hash >> 32) & 0xFFFF_FFFF) as u32;
    let clk_sv = ctx.clk_sv;
    let rst_sv = ctx.rst_sv;
    let uses_word_rle = geom.uses_word_rle();
    let uses_delta_rle = geom.uses_delta_rle();
    let uses_byte_packer = geom.uses_byte_packer();
    let hysteresis = if page_words > 0 && page_words < rd {
        page_words
    } else {
        4
    };

    let bus_expr = if pw > raw_total {
        let pad = pw - raw_total;
        if ctx.bus_expr.starts_with('{') && ctx.bus_expr.ends_with('}') {
            format!("{{{pad}'d0, {}}}", &ctx.bus_expr[1..ctx.bus_expr.len() - 1])
        } else {
            format!("{{{pad}'d0, {}}}", ctx.bus_expr)
        }
    } else {
        ctx.bus_expr.to_owned()
    };

    let use_typed_structs = has_dbg_globals && !ctx.top_is_dot_v;
    let (t_req, t_resp, t_cfg, t_stream) = if use_typed_structs {
        (
            "lucid_globals::T_DbgDefs_reg_req",
            "lucid_globals::T_DbgDefs_reg_resp",
            "lucid_globals::T_DbgDefs_cfg_shift",
            "lucid_globals::T_DbgDefs_stream_out",
        )
    } else {
        ("wire [41:0]", "wire [32:0]", "wire [8:0]", "wire [36:0]")
    };

    let mut out = String::with_capacity(4096);
    writeln!(
        out,
        "\n    // --- Alchitry In-Chip Hardware Debugger Auto-Instrumentation (v2) ---"
    )
    .unwrap();
    writeln!(out, "    wire [{pw}-1:0] __alchitry_dbg_bus;").unwrap();
    writeln!(out, "    assign __alchitry_dbg_bus = {bus_expr};").unwrap();
    writeln!(out, "    {t_req} __alchitry_dbg_reg_req;").unwrap();
    writeln!(out, "    {t_resp} __alchitry_dbg_reg_resp;").unwrap();
    writeln!(out, "    {t_cfg} __alchitry_dbg_cfg_shift;").unwrap();
    writeln!(out, "    {t_stream} __alchitry_dbg_stream_out;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_stream_ready;").unwrap();

    // Unpack byte-wide cfg_shift fields compatibly for both .sv structs and .v raw vectors
    writeln!(out, "    wire __alchitry_dbg_cfg_en;").unwrap();
    writeln!(out, "    wire [7:0] __alchitry_dbg_cfg_data;").unwrap();
    if use_typed_structs {
        writeln!(
            out,
            "    assign __alchitry_dbg_cfg_en = __alchitry_dbg_cfg_shift.en;"
        )
        .unwrap();
        writeln!(
            out,
            "    assign __alchitry_dbg_cfg_data = __alchitry_dbg_cfg_shift.data;"
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "    assign __alchitry_dbg_cfg_en = __alchitry_dbg_cfg_shift[8];"
        )
        .unwrap();
        writeln!(
            out,
            "    assign __alchitry_dbg_cfg_data = __alchitry_dbg_cfg_shift[7:0];"
        )
        .unwrap();
    }

    // Core status & control wires
    writeln!(out, "    wire [2:0] __alchitry_dbg_fsm_state;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_wrapped;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_overflow;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_has_data;").unwrap();
    writeln!(out, "    wire [15:0] __alchitry_dbg_wptr;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_sample_cnt_lo;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_sample_cnt_hi;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_trig_pos_lo;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_dropped_total;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_gap_info;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_gap_delta;").unwrap();
    writeln!(out, "    wire [31:0] __alchitry_dbg_gap_len;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_sample_accept;").unwrap();

    writeln!(out, "    wire __alchitry_dbg_arm_pulse;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_force_pulse;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_stop_pulse;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_clear_pulse;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_gap_pop;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_stream_mode;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_rle_enable;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_capturing;").unwrap();
    writeln!(out, "    wire __alchitry_dbg_sample_ce;").unwrap();
    writeln!(out, "    wire [11:0] __alchitry_dbg_eff_k;").unwrap();
    writeln!(out, "    wire [3:0] __alchitry_dbg_eff_log2_k;").unwrap();
    writeln!(out, "    wire [15:0] __alchitry_dbg_post_words;").unwrap();
    writeln!(out, "    wire [15:0] __alchitry_dbg_holdoff;").unwrap();

    writeln!(
        out,
        "    wire __alchitry_dbg_armed = (__alchitry_dbg_fsm_state == 3'd1) && !__alchitry_dbg_clear_pulse;"
    )
    .unwrap();
    if uses_word_rle || uses_delta_rle {
        writeln!(
            out,
            "    wire __alchitry_dbg_streaming = (__alchitry_dbg_fsm_state == 3'd4);"
        )
        .unwrap();
    }
    if uses_delta_rle {
        writeln!(
            out,
            "    wire __alchitry_dbg_post_trig = (__alchitry_dbg_fsm_state == 3'd2);"
        )
        .unwrap();
    }
    if uses_word_rle {
        writeln!(
            out,
            "    wire __alchitry_dbg_mem_done = (__alchitry_dbg_fsm_state == 3'd3);"
        )
        .unwrap();
    }

    // 1. Register bank (discovery ROM + control + optional decimation divider)
    writeln!(
        out,
        "    dbg_reg_bank #(\n\
         \x20       .PROBE_WIDTH({pw}),\n\
         \x20       .CAPTURE_WIDTH({cw}),\n\
         \x20       .TRIGGER_WIDTH({tw}),\n\
         \x20       .RAM_WIDTH({rw}),\n\
         \x20       .RAM_DEPTH({rd}),\n\
         \x20       .PAGE_WORDS({page_words}),\n\
         \x20       .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n\
         \x20       .SCHEMA_HASH_HI(32'h{hash_hi:08X}),\n\
         \x20       .CAPS(32'h{caps:08X}),\n\
         \x20       .HAS_FLEX({has_flex}),\n\
         \x20       .ENABLE_STREAMING({en_stream}),\n\
         \x20       .ENABLE_DECIMATION({en_decim}),\n\
         \x20       .ENABLE_HOLDOFF({en_holdoff})\n\
         \x20   ) __alchitry_dbg_regs (\n\
         \x20       .clk({clk_sv}),\n\
         \x20       .rst({rst_sv}),\n\
         \x20       .req(__alchitry_dbg_reg_req),\n\
         \x20       .resp(__alchitry_dbg_reg_resp),\n\
         \x20       .fsm_state(__alchitry_dbg_fsm_state),\n\
         \x20       .wrapped(__alchitry_dbg_wrapped),\n\
         \x20       .overflow_seen(__alchitry_dbg_overflow),\n\
         \x20       .has_data(__alchitry_dbg_has_data),\n\
         \x20       .wptr(__alchitry_dbg_wptr),\n\
         \x20       .sample_cnt_lo(__alchitry_dbg_sample_cnt_lo),\n\
         \x20       .sample_cnt_hi(__alchitry_dbg_sample_cnt_hi),\n\
         \x20       .trig_pos_lo(__alchitry_dbg_trig_pos_lo),\n\
         \x20       .dropped_total(__alchitry_dbg_dropped_total),\n\
         \x20       .gap_info(__alchitry_dbg_gap_info),\n\
         \x20       .gap_delta(__alchitry_dbg_gap_delta),\n\
         \x20       .gap_len(__alchitry_dbg_gap_len),\n\
         \x20       .arm_pulse(__alchitry_dbg_arm_pulse),\n\
         \x20       .force_pulse(__alchitry_dbg_force_pulse),\n\
         \x20       .stop_pulse(__alchitry_dbg_stop_pulse),\n\
         \x20       .clear_pulse(__alchitry_dbg_clear_pulse),\n\
         \x20       .gap_pop(__alchitry_dbg_gap_pop),\n\
         \x20       .stream_mode(__alchitry_dbg_stream_mode),\n\
         \x20       .rle_enable(__alchitry_dbg_rle_enable),\n\
         \x20       .capturing(__alchitry_dbg_capturing),\n\
         \x20       .sample_ce(__alchitry_dbg_sample_ce),\n\
         \x20       .eff_k(__alchitry_dbg_eff_k),\n\
         \x20       .eff_log2_k(__alchitry_dbg_eff_log2_k),\n\
         \x20       .post_trigger_words(__alchitry_dbg_post_words),\n\
         \x20       .holdoff_count(__alchitry_dbg_holdoff)\n\
         \x20   );"
    )
    .unwrap();

    // 2. Per-bit pipelined trigger matcher (daisy-chained after compactor if present;
    //    bypassed completely with zero LUTs/FFs when trigger_width == 0).
    let comp_cfg_out = if tw > 0 && !matches!(geom.flex_buffer, FlexibleBufferMode::None) {
        writeln!(out, "    wire [7:0] __alchitry_dbg_comp_cfg_out;").unwrap();
        "__alchitry_dbg_comp_cfg_out"
    } else {
        ""
    };
    let trig_cfg_in = if matches!(geom.flex_buffer, FlexibleBufferMode::None) {
        "__alchitry_dbg_cfg_data"
    } else {
        comp_cfg_out
    };
    if tw > 0 {
        let trig_slices: Vec<String> = manifest_signals
            .iter()
            .filter(|s| s.triggerable)
            .rev()
            .map(|s| {
                if s.width == 1 {
                    format!("__alchitry_dbg_bus[{}]", s.lsb)
                } else {
                    format!("__alchitry_dbg_bus[{}:{}]", s.lsb + s.width - 1, s.lsb)
                }
            })
            .collect();
        let trig_bus_expr = if trig_slices.len() == 1 {
            trig_slices[0].clone()
        } else {
            format!("{{{}}}", trig_slices.join(", "))
        };
        writeln!(
            out,
            "    wire [{tw}-1:0] __alchitry_dbg_trig_bus = {trig_bus_expr};"
        )
        .unwrap();
        writeln!(out, "    wire __alchitry_dbg_trig_valid;").unwrap();
        writeln!(out, "    wire [{pw}-1:0] __alchitry_dbg_trig_data;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_trig_fire;").unwrap();
        writeln!(
            out,
            "    dbg_trigger_basic #(\n\
             \x20       .WIDTH({pw}),\n\
             \x20       .TRIG_WIDTH({tw}),\n\
             \x20       .ENABLE_HOLDOFF({en_holdoff})\n\
             \x20   ) __alchitry_dbg_trig (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .data_in(__alchitry_dbg_bus),\n\
             \x20       .trig_data_in(__alchitry_dbg_trig_bus),\n\
             \x20       .armed(__alchitry_dbg_armed),\n\
             \x20       .sample_ce(__alchitry_dbg_sample_ce),\n\
             \x20       .holdoff(__alchitry_dbg_holdoff),\n\
             \x20       .cfg_shift_en(__alchitry_dbg_cfg_en),\n\
             \x20       .cfg_shift_in({trig_cfg_in}),\n\
             \x20       .valid_out(__alchitry_dbg_trig_valid),\n\
             \x20       .data_out(__alchitry_dbg_trig_data),\n\
             \x20       .triggered(__alchitry_dbg_trig_fire)\n\
             \x20   );"
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "    wire __alchitry_dbg_trig_valid = __alchitry_dbg_sample_ce;"
        )
        .unwrap();
        writeln!(
            out,
            "    wire [{pw}-1:0] __alchitry_dbg_trig_data = __alchitry_dbg_bus;"
        )
        .unwrap();
        writeln!(out, "    wire __alchitry_dbg_trig_fire = 1'b0;").unwrap();
    }
    writeln!(
        out,
        "    wire __alchitry_dbg_gated_valid = __alchitry_dbg_trig_valid & __alchitry_dbg_sample_accept;"
    )
    .unwrap();

    // 3. Optional flexible buffer front-end -> (stage_valid, stage_data[cw-1:0], stage_trig)
    let (stage_valid, stage_data, stage_trig) = match geom.flex_buffer {
        FlexibleBufferMode::None => (
            "__alchitry_dbg_gated_valid",
            "__alchitry_dbg_trig_data",
            "__alchitry_dbg_trig_fire",
        ),
        FlexibleBufferMode::PowerOfTwo => {
            writeln!(out, "    wire __alchitry_dbg_comp_valid;").unwrap();
            writeln!(out, "    wire [{cw}-1:0] __alchitry_dbg_comp_data;").unwrap();
            writeln!(out, "    wire __alchitry_dbg_comp_trig;").unwrap();
            writeln!(
                out,
                "    dbg_compactor #(\n\
                 \x20       .IN_WIDTH({pw}),\n\
                 \x20       .OUT_WIDTH({cw})\n\
                 \x20   ) __alchitry_dbg_comp (\n\
                 \x20       .clk({clk_sv}),\n\
                 \x20       .rst({rst_sv}),\n\
                 \x20       .clear(__alchitry_dbg_clear_pulse),\n\
                 \x20       .valid_in(__alchitry_dbg_gated_valid),\n\
                 \x20       .data_in(__alchitry_dbg_trig_data),\n\
                 \x20       .trig_in(__alchitry_dbg_trig_fire),\n\
                 \x20       .k_active(__alchitry_dbg_eff_k),\n\
                 \x20       .cfg_shift_en(__alchitry_dbg_cfg_en),\n\
                 \x20       .cfg_shift_in(__alchitry_dbg_cfg_data),\n\
                 \x20       .cfg_shift_out({comp_cfg_out}),\n\
                 \x20       .valid_out(__alchitry_dbg_comp_valid),\n\
                 \x20       .data_out(__alchitry_dbg_comp_data),\n\
                 \x20       .trig_out(__alchitry_dbg_comp_trig)\n\
                 \x20   );"
            )
            .unwrap();

            writeln!(out, "    wire __alchitry_dbg_flex_valid;").unwrap();
            writeln!(out, "    wire [{cw}-1:0] __alchitry_dbg_flex_data;").unwrap();
            writeln!(out, "    wire __alchitry_dbg_flex_trig;").unwrap();
            writeln!(
                out,
                "    dbg_packer_pow2 #(\n\
                 \x20       .WIDTH({cw})\n\
                 \x20   ) __alchitry_dbg_pow2 (\n\
                 \x20       .clk({clk_sv}),\n\
                 \x20       .rst({rst_sv}),\n\
                 \x20       .clear(__alchitry_dbg_clear_pulse),\n\
                 \x20       .sample_valid(__alchitry_dbg_comp_valid),\n\
                 \x20       .sample_data(__alchitry_dbg_comp_data),\n\
                 \x20       .sample_trig(__alchitry_dbg_comp_trig),\n\
                 \x20       .log2_k(__alchitry_dbg_eff_log2_k),\n\
                 \x20       .word_valid(__alchitry_dbg_flex_valid),\n\
                 \x20       .word_data(__alchitry_dbg_flex_data),\n\
                 \x20       .word_trig(__alchitry_dbg_flex_trig)\n\
                 \x20   );"
            )
            .unwrap();

            (
                "__alchitry_dbg_flex_valid",
                "__alchitry_dbg_flex_data",
                "__alchitry_dbg_flex_trig",
            )
        }
        FlexibleBufferMode::ByteExact => {
            writeln!(out, "    wire __alchitry_dbg_comp_valid;").unwrap();
            writeln!(out, "    wire [{cw}-1:0] __alchitry_dbg_comp_data;").unwrap();
            writeln!(out, "    wire __alchitry_dbg_comp_trig;").unwrap();
            writeln!(
                out,
                "    dbg_compactor #(\n\
                 \x20       .IN_WIDTH({pw}),\n\
                 \x20       .OUT_WIDTH({cw})\n\
                 \x20   ) __alchitry_dbg_comp (\n\
                 \x20       .clk({clk_sv}),\n\
                 \x20       .rst({rst_sv}),\n\
                 \x20       .clear(__alchitry_dbg_clear_pulse),\n\
                 \x20       .valid_in(__alchitry_dbg_gated_valid),\n\
                 \x20       .data_in(__alchitry_dbg_trig_data),\n\
                 \x20       .trig_in(__alchitry_dbg_trig_fire),\n\
                 \x20       .k_active(__alchitry_dbg_eff_k),\n\
                 \x20       .cfg_shift_en(__alchitry_dbg_cfg_en),\n\
                 \x20       .cfg_shift_in(__alchitry_dbg_cfg_data),\n\
                 \x20       .cfg_shift_out({comp_cfg_out}),\n\
                 \x20       .valid_out(__alchitry_dbg_comp_valid),\n\
                 \x20       .data_out(__alchitry_dbg_comp_data),\n\
                 \x20       .trig_out(__alchitry_dbg_comp_trig)\n\
                 \x20   );"
            )
            .unwrap();

            writeln!(out, "    wire __alchitry_dbg_flex_valid;").unwrap();
            writeln!(out, "    wire [{cw}-1:0] __alchitry_dbg_flex_data;").unwrap();
            writeln!(out, "    wire __alchitry_dbg_flex_trig;").unwrap();
            writeln!(
                out,
                "    dbg_sub_byte_packer #(\n\
                 \x20       .WIDTH({cw})\n\
                 \x20   ) __alchitry_dbg_sub_byte (\n\
                 \x20       .clk({clk_sv}),\n\
                 \x20       .rst({rst_sv}),\n\
                 \x20       .clear(__alchitry_dbg_clear_pulse),\n\
                 \x20       .sample_valid(__alchitry_dbg_comp_valid),\n\
                 \x20       .sample_data(__alchitry_dbg_comp_data),\n\
                 \x20       .sample_trig(__alchitry_dbg_comp_trig),\n\
                 \x20       .k_active(__alchitry_dbg_eff_k),\n\
                 \x20       .word_valid(__alchitry_dbg_flex_valid),\n\
                 \x20       .word_data(__alchitry_dbg_flex_data),\n\
                 \x20       .word_trig(__alchitry_dbg_flex_trig)\n\
                 \x20   );"
            )
            .unwrap();

            (
                "__alchitry_dbg_flex_valid",
                "__alchitry_dbg_flex_data",
                "__alchitry_dbg_flex_trig",
            )
        }
    };

    // 4. Optional compression / byte-lane packing -> (wr_valid, wr_data[rw-1:0], wr_trig)
    let (wr_valid, wr_data, wr_trig) = if uses_word_rle {
        writeln!(out, "    wire __alchitry_dbg_wr_valid;").unwrap();
        writeln!(out, "    wire [{rw}-1:0] __alchitry_dbg_wr_data;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_wr_trig;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_hb_tick;").unwrap();
        writeln!(
            out,
            "    dbg_word_rle #(\n\
             \x20       .DATA_WIDTH({cw}),\n\
             \x20       .TAG_WIDTH({tag_width})\n\
             \x20   ) __alchitry_dbg_word_rle (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .clear(__alchitry_dbg_clear_pulse),\n\
             \x20       .rle_enable(__alchitry_dbg_rle_enable),\n\
             \x20       .streaming(__alchitry_dbg_streaming),\n\
             \x20       .in_valid({stage_valid}),\n\
             \x20       .in_data({stage_data}),\n\
             \x20       .in_trig({stage_trig}),\n\
             \x20       .out_valid(__alchitry_dbg_wr_valid),\n\
             \x20       .out_word(__alchitry_dbg_wr_data),\n\
             \x20       .out_trig(__alchitry_dbg_wr_trig),\n\
             \x20       .hb_tick(__alchitry_dbg_hb_tick)\n\
             \x20   );"
        )
        .unwrap();
        (
            "__alchitry_dbg_wr_valid",
            "__alchitry_dbg_wr_data",
            "__alchitry_dbg_wr_trig",
        )
    } else if uses_delta_rle {
        let num_bytes = cw.div_ceil(8);
        let sample_w = num_bytes * 8;
        let ram_bytes = rw / 8;
        let max_tok_bytes = (num_bytes + 2).max(4);
        let tok_w = max_tok_bytes * 8;
        let enable_delta = u32::from(geom.enable_delta());
        // For None and PowerOfTwo, all CAPTURE_WIDTH bits of the incoming word are active
        // (dbg_packer_pow2 always outputs full CAPTURE_WIDTH packed words). Only ByteExact
        // narrows the active byte count dynamically via eff_k.
        let delta_k_expr = if matches!(geom.flex_buffer, FlexibleBufferMode::ByteExact) {
            "__alchitry_dbg_eff_k".to_owned()
        } else {
            format!("12'd{cw}")
        };

        writeln!(out, "    wire __alchitry_dbg_tok_valid;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_tok_is_rle;").unwrap();
        writeln!(out, "    wire [{tok_w}-1:0] __alchitry_dbg_tok_bytes;").unwrap();
        writeln!(out, "    wire [4:0] __alchitry_dbg_tok_len;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_tok_trig;").unwrap();
        writeln!(out, "    wire [{sample_w}-1:0] __alchitry_dbg_tok_sample;").unwrap();
        writeln!(out, "    wire [4:0] __alchitry_dbg_active_bytes;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_hb_tick;").unwrap();
        writeln!(
            out,
            "    dbg_delta_rle #(\n\
             \x20       .CAPTURE_WIDTH({cw}),\n\
             \x20       .ENABLE_DELTA({enable_delta})\n\
             \x20   ) __alchitry_dbg_delta_rle (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .clear(__alchitry_dbg_clear_pulse),\n\
             \x20       .rle_enable(__alchitry_dbg_rle_enable),\n\
             \x20       .streaming(__alchitry_dbg_streaming),\n\
             \x20       .post_trigger(__alchitry_dbg_post_trig),\n\
             \x20       .k_active({delta_k_expr}),\n\
             \x20       .sample_valid({stage_valid}),\n\
             \x20       .sample_data({stage_data}),\n\
             \x20       .sample_trig({stage_trig}),\n\
             \x20       .tok_valid(__alchitry_dbg_tok_valid),\n\
             \x20       .tok_is_rle(__alchitry_dbg_tok_is_rle),\n\
             \x20       .tok_bytes(__alchitry_dbg_tok_bytes),\n\
             \x20       .tok_len(__alchitry_dbg_tok_len),\n\
             \x20       .tok_trig(__alchitry_dbg_tok_trig),\n\
             \x20       .tok_sample(__alchitry_dbg_tok_sample),\n\
             \x20       .active_bytes(__alchitry_dbg_active_bytes),\n\
             \x20       .hb_tick(__alchitry_dbg_hb_tick)\n\
             \x20   );"
        )
        .unwrap();

        writeln!(out, "    wire __alchitry_dbg_wr_valid;").unwrap();
        writeln!(out, "    wire [{rw}-1:0] __alchitry_dbg_wr_data;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_wr_trig;").unwrap();
        writeln!(
            out,
            "    dbg_byte_packer #(\n\
             \x20       .RAM_BYTES({ram_bytes}),\n\
             \x20       .NUM_BYTES({num_bytes}),\n\
             \x20       .MAX_TOK_BYTES({max_tok_bytes}),\n\
             \x20       .PAGED(1),\n\
             \x20       .PAGE_WORDS({page_words})\n\
             \x20   ) __alchitry_dbg_byte_packer (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .clear(__alchitry_dbg_clear_pulse),\n\
             \x20       .armed(__alchitry_dbg_armed),\n\
             \x20       .flush_now(__alchitry_dbg_hb_tick),\n\
             \x20       .active_bytes(__alchitry_dbg_active_bytes),\n\
             \x20       .tok_valid(__alchitry_dbg_tok_valid),\n\
             \x20       .tok_is_rle(__alchitry_dbg_tok_is_rle),\n\
             \x20       .tok_bytes(__alchitry_dbg_tok_bytes),\n\
             \x20       .tok_len(__alchitry_dbg_tok_len),\n\
             \x20       .tok_trig(__alchitry_dbg_tok_trig),\n\
             \x20       .tok_sample(__alchitry_dbg_tok_sample),\n\
             \x20       .word_valid(__alchitry_dbg_wr_valid),\n\
             \x20       .word_data(__alchitry_dbg_wr_data),\n\
             \x20       .word_trig(__alchitry_dbg_wr_trig)\n\
             \x20   );"
        )
        .unwrap();
        (
            "__alchitry_dbg_wr_valid",
            "__alchitry_dbg_wr_data",
            "__alchitry_dbg_wr_trig",
        )
    } else if uses_byte_packer {
        // (ByteExact, Off): raw continuous byte-exact packer into 32-bit-multiple BRAM words
        let num_bytes = cw.div_ceil(8);
        let sample_w = num_bytes * 8;
        let ram_bytes = rw / 8;
        let padded_data_expr = if sample_w > cw {
            let pad = sample_w - cw;
            format!("{{{pad}'d0, {stage_data}}}")
        } else {
            stage_data.to_owned()
        };

        writeln!(
            out,
            "    wire [7:0] __alchitry_dbg_eff_k_clamped = (__alchitry_dbg_eff_k == 12'd0 || __alchitry_dbg_eff_k > 12'd{cw}) ? 8'd{cw} : __alchitry_dbg_eff_k[7:0];"
        )
        .unwrap();
        writeln!(
            out,
            "    wire [8:0] __alchitry_dbg_ab_sum = {{1'b0, __alchitry_dbg_eff_k_clamped}} + 9'd7;"
        )
        .unwrap();
        writeln!(
            out,
            "    wire [4:0] __alchitry_dbg_active_bytes = __alchitry_dbg_ab_sum[7:3];"
        )
        .unwrap();
        writeln!(out, "    wire [{sample_w}-1:0] __alchitry_dbg_raw_tok;").unwrap();
        writeln!(
            out,
            "    assign __alchitry_dbg_raw_tok = {padded_data_expr};"
        )
        .unwrap();
        writeln!(out, "    wire __alchitry_dbg_wr_valid;").unwrap();
        writeln!(out, "    wire [{rw}-1:0] __alchitry_dbg_wr_data;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_wr_trig;").unwrap();
        writeln!(
            out,
            "    dbg_byte_packer #(\n\
             \x20       .RAM_BYTES({ram_bytes}),\n\
             \x20       .NUM_BYTES({num_bytes}),\n\
             \x20       .MAX_TOK_BYTES({num_bytes}),\n\
             \x20       .PAGED(0),\n\
             \x20       .PAGE_WORDS(8)\n\
             \x20   ) __alchitry_dbg_byte_packer (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .clear(__alchitry_dbg_clear_pulse),\n\
             \x20       .armed(1'b0),\n\
             \x20       .flush_now(1'b0),\n\
             \x20       .active_bytes(__alchitry_dbg_active_bytes),\n\
             \x20       .tok_valid({stage_valid}),\n\
             \x20       .tok_is_rle(1'b0),\n\
             \x20       .tok_bytes(__alchitry_dbg_raw_tok),\n\
             \x20       .tok_len(5'd0),\n\
             \x20       .tok_trig({stage_trig}),\n\
             \x20       .tok_sample({sample_w}'d0),\n\
             \x20       .word_valid(__alchitry_dbg_wr_valid),\n\
             \x20       .word_data(__alchitry_dbg_wr_data),\n\
             \x20       .word_trig(__alchitry_dbg_wr_trig)\n\
             \x20   );"
        )
        .unwrap();
        (
            "__alchitry_dbg_wr_valid",
            "__alchitry_dbg_wr_data",
            "__alchitry_dbg_wr_trig",
        )
    } else {
        (stage_valid, stage_data, stage_trig)
    };

    // 5. Unified zero-bubble memory controller (+ optional zero-bubble word-RLE coalescer)
    if uses_word_rle {
        writeln!(out, "    {t_stream} __alchitry_dbg_mem_stream_unused;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_raw_valid;").unwrap();
        writeln!(out, "    wire [{rw}-1:0] __alchitry_dbg_raw_data;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_raw_ready;").unwrap();
        writeln!(out, "    wire __alchitry_dbg_mem_has_data;").unwrap();
        writeln!(
            out,
            "    dbg_mem_ctrl #(\n\
             \x20       .RAM_WIDTH({rw}),\n\
             \x20       .RAM_DEPTH({rd}),\n\
             \x20       .HYSTERESIS({hysteresis}),\n\
             \x20       .USE_RAW_ENTRY(1),\n\
             \x20       .ENABLE_STREAMING({en_stream})\n\
             \x20   ) __alchitry_dbg_mem (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .arm_pulse(__alchitry_dbg_arm_pulse),\n\
             \x20       .force_pulse(__alchitry_dbg_force_pulse),\n\
             \x20       .stop_pulse(__alchitry_dbg_stop_pulse),\n\
             \x20       .stream_mode(__alchitry_dbg_stream_mode),\n\
             \x20       .post_trigger_words(__alchitry_dbg_post_words),\n\
             \x20       .wr_valid({wr_valid}),\n\
             \x20       .wr_data({wr_data}),\n\
             \x20       .trigger_fire({wr_trig}),\n\
             \x20       .sample_in_valid(__alchitry_dbg_trig_valid),\n\
             \x20       .sample_accept(__alchitry_dbg_sample_accept),\n\
             \x20       .gap_pop(__alchitry_dbg_gap_pop),\n\
             \x20       .gap_info(__alchitry_dbg_gap_info),\n\
             \x20       .gap_delta(__alchitry_dbg_gap_delta),\n\
             \x20       .gap_len(__alchitry_dbg_gap_len),\n\
             \x20       .stream_out(__alchitry_dbg_mem_stream_unused),\n\
             \x20       .stream_ready(1'b0),\n\
             \x20       .raw_entry_valid(__alchitry_dbg_raw_valid),\n\
             \x20       .raw_entry_data(__alchitry_dbg_raw_data),\n\
             \x20       .raw_entry_ready(__alchitry_dbg_raw_ready),\n\
             \x20       .fsm_state(__alchitry_dbg_fsm_state),\n\
             \x20       .wrapped(__alchitry_dbg_wrapped),\n\
             \x20       .overflow_seen(__alchitry_dbg_overflow),\n\
             \x20       .has_data(__alchitry_dbg_mem_has_data),\n\
             \x20       .wptr_out(__alchitry_dbg_wptr),\n\
             \x20       .sample_cnt_lo(__alchitry_dbg_sample_cnt_lo),\n\
             \x20       .sample_cnt_hi(__alchitry_dbg_sample_cnt_hi),\n\
             \x20       .trig_pos_lo(__alchitry_dbg_trig_pos_lo),\n\
             \x20       .dropped_total(__alchitry_dbg_dropped_total)\n\
             \x20   );"
        )
        .unwrap();

        writeln!(
            out,
            "    dbg_rle_coalescer #(\n\
             \x20       .DATA_WIDTH({cw}),\n\
             \x20       .TAG_WIDTH({tag_width})\n\
             \x20   ) __alchitry_dbg_coalescer (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .clear(__alchitry_dbg_clear_pulse),\n\
             \x20       .mem_done(__alchitry_dbg_mem_done),\n\
             \x20       .streaming(__alchitry_dbg_streaming),\n\
             \x20       .mem_has_data(__alchitry_dbg_mem_has_data),\n\
             \x20       .rle_valid({wr_valid}),\n\
             \x20       .hb_tick(__alchitry_dbg_hb_tick),\n\
             \x20       .entry_valid(__alchitry_dbg_raw_valid),\n\
             \x20       .entry_data(__alchitry_dbg_raw_data),\n\
             \x20       .entry_ready(__alchitry_dbg_raw_ready),\n\
             \x20       .flags_in({{__alchitry_dbg_overflow, __alchitry_dbg_fsm_state}}),\n\
             \x20       .has_data(__alchitry_dbg_has_data),\n\
             \x20       .stream_out(__alchitry_dbg_stream_out),\n\
             \x20       .stream_ready(__alchitry_dbg_stream_ready)\n\
             \x20   );"
        )
        .unwrap();
    } else {
        writeln!(out, "    wire __alchitry_dbg_raw_valid_unused;").unwrap();
        writeln!(out, "    wire [{rw}-1:0] __alchitry_dbg_raw_data_unused;").unwrap();
        writeln!(
            out,
            "    dbg_mem_ctrl #(\n\
             \x20       .RAM_WIDTH({rw}),\n\
             \x20       .RAM_DEPTH({rd}),\n\
             \x20       .HYSTERESIS({hysteresis}),\n\
             \x20       .USE_RAW_ENTRY(0),\n\
             \x20       .ENABLE_STREAMING({en_stream})\n\
             \x20   ) __alchitry_dbg_mem (\n\
             \x20       .clk({clk_sv}),\n\
             \x20       .rst({rst_sv}),\n\
             \x20       .arm_pulse(__alchitry_dbg_arm_pulse),\n\
             \x20       .force_pulse(__alchitry_dbg_force_pulse),\n\
             \x20       .stop_pulse(__alchitry_dbg_stop_pulse),\n\
             \x20       .stream_mode(__alchitry_dbg_stream_mode),\n\
             \x20       .post_trigger_words(__alchitry_dbg_post_words),\n\
             \x20       .wr_valid({wr_valid}),\n\
             \x20       .wr_data({wr_data}),\n\
             \x20       .trigger_fire({wr_trig}),\n\
             \x20       .sample_in_valid(__alchitry_dbg_trig_valid),\n\
             \x20       .sample_accept(__alchitry_dbg_sample_accept),\n\
             \x20       .gap_pop(__alchitry_dbg_gap_pop),\n\
             \x20       .gap_info(__alchitry_dbg_gap_info),\n\
             \x20       .gap_delta(__alchitry_dbg_gap_delta),\n\
             \x20       .gap_len(__alchitry_dbg_gap_len),\n\
             \x20       .stream_out(__alchitry_dbg_stream_out),\n\
             \x20       .stream_ready(__alchitry_dbg_stream_ready),\n\
             \x20       .raw_entry_valid(__alchitry_dbg_raw_valid_unused),\n\
             \x20       .raw_entry_data(__alchitry_dbg_raw_data_unused),\n\
             \x20       .raw_entry_ready(1'b0),\n\
             \x20       .fsm_state(__alchitry_dbg_fsm_state),\n\
             \x20       .wrapped(__alchitry_dbg_wrapped),\n\
             \x20       .overflow_seen(__alchitry_dbg_overflow),\n\
             \x20       .has_data(__alchitry_dbg_has_data),\n\
             \x20       .wptr_out(__alchitry_dbg_wptr),\n\
             \x20       .sample_cnt_lo(__alchitry_dbg_sample_cnt_lo),\n\
             \x20       .sample_cnt_hi(__alchitry_dbg_sample_cnt_hi),\n\
             \x20       .trig_pos_lo(__alchitry_dbg_trig_pos_lo),\n\
             \x20       .dropped_total(__alchitry_dbg_dropped_total)\n\
             \x20   );"
        )
        .unwrap();
    }

    // 6. Transport adapter
    match transport {
        InstrumentTransport::Jtag { chain } => {
            writeln!(
                out,
                "    dbg_transport_jtag #(\n\
                 \x20       .JTAG_CHAIN({chain})\n\
                 \x20   ) __alchitry_dbg_transport (\n\
                 \x20       .clk({clk_sv}),\n\
                 \x20       .rst({rst_sv}),\n\
                 \x20       .reg_req(__alchitry_dbg_reg_req),\n\
                 \x20       .reg_resp(__alchitry_dbg_reg_resp),\n\
                 \x20       .cfg_shift(__alchitry_dbg_cfg_shift),\n\
                 \x20       .stream_out(__alchitry_dbg_stream_out),\n\
                 \x20       .stream_ready(__alchitry_dbg_stream_ready)\n\
                 \x20   );"
            )
            .unwrap();
        }
        InstrumentTransport::Spi => {
            writeln!(
                out,
                "    dbg_transport_spi __alchitry_dbg_transport (\n\
                 \x20       .clk({clk_sv}),\n\
                 \x20       .rst({rst_sv}),\n\
                 \x20       .sck(dbg_sck),\n\
                 \x20       .mosi(dbg_mosi),\n\
                 \x20       .miso(dbg_miso),\n\
                 \x20       .cs_n(dbg_cs_n),\n\
                 \x20       .reg_req(__alchitry_dbg_reg_req),\n\
                 \x20       .reg_resp(__alchitry_dbg_reg_resp),\n\
                 \x20       .cfg_shift(__alchitry_dbg_cfg_shift),\n\
                 \x20       .stream_out(__alchitry_dbg_stream_out),\n\
                 \x20       .stream_ready(__alchitry_dbg_stream_ready)\n\
                 \x20   );"
            )
            .unwrap();
        }
        InstrumentTransport::Ft => {}
    }

    out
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
                triggerable: true,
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

        // Artix-7 (Au) -> default PowerOfTwo + Word + Auto->Jtag + Vivado XDC
        let au_dir = dir.join("au");
        let mut tr_au = make_translation();
        let staged_au =
            stage_debug_instrumentation(&mut tr_au, "alchitry_top", Board::Au, &config, &au_dir)
                .unwrap()
                .expect("expected staged debug artifacts for Au");
        assert_eq!(
            staged_au.manifest.flex_buffer,
            FlexibleBufferMode::PowerOfTwo
        );
        assert_eq!(staged_au.manifest.rle_mode, DebugRleMode::Word);
        assert_eq!(staged_au.manifest.transport, DebugTransportChoice::Jtag);
        assert!(staged_au.xdc_path.as_ref().is_some_and(|p| p.is_file()));
        assert!(staged_au.manifest_path.is_file());
        let reloaded = load_debug_manifest(&au_dir).unwrap();
        assert_eq!(reloaded.schema_hash, staged_au.manifest.schema_hash);
        assert!(tr_au.files[0].text.contains("dbg_reg_bank"));
        assert!(tr_au.files[0].text.contains("dbg_word_rle"));
        assert!(tr_au.files[0].text.contains("dbg_rle_coalescer"));
        assert!(tr_au.files[0].text.contains("dbg_transport_jtag"));

        // iCE40 (Cu) -> None + Off + Auto->Spi (no Vivado XDC)
        let cu_dir = dir.join("cu");
        let mut cu_cfg = config.clone();
        cu_cfg.flex_buffer = FlexibleBufferMode::None;
        cu_cfg.rle_mode = DebugRleMode::Off;
        let mut tr_cu = make_translation();
        let staged_cu =
            stage_debug_instrumentation(&mut tr_cu, "alchitry_top", Board::Cu, &cu_cfg, &cu_dir)
                .unwrap()
                .expect("expected staged debug artifacts for Cu");
        assert_eq!(staged_cu.manifest.flex_buffer, FlexibleBufferMode::None);
        assert_eq!(staged_cu.manifest.rle_mode, DebugRleMode::Off);
        assert_eq!(staged_cu.manifest.transport, DebugTransportChoice::Spi);
        assert!(staged_cu.xdc_path.is_none());
        assert!(tr_cu.files[0].text.contains("dbg_reg_bank"));
        assert!(tr_cu.files[0].text.contains("dbg_mem_ctrl"));
        assert!(tr_cu.files[0].text.contains("dbg_transport_spi"));
        assert!(!tr_cu.files[0].text.contains("dbg_compactor"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_omitted_signal_widths_clamps_rom_limits_places_xdc_in_constraint_and_stages_components()
     {
        let mut config = DebugConfig {
            enabled: true,
            flex_buffer: FlexibleBufferMode::ByteExact,
            rle_mode: DebugRleMode::Byte,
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
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "state".to_owned(),
                    width: None, // must infer 4 from `logic [3:0] D_state_q`!
                    radix: None,
                    triggerable: true,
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
                            signed: false,
                        },
                        lucid_sv::SignalName {
                            lucid_name: "state.q".into(),
                            sv_name: "D_state_q".into(),
                            kind: "DffQ".into(),
                            start: 0,
                            end: 0,
                            shape: None,
                            dims: vec![4],
                            signed: false,
                        },
                    ],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                }],
                sv_modules: Vec::new(),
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
            tr.files.iter().any(|f| f.name == "dbg_delta_rle.sv"),
            "stage_debug_instrumentation did not translate required Debug RTL components"
        );
        assert!(
            tr.files.iter().any(|f| f.name == "dbg_byte_packer.sv"),
            "stage_debug_instrumentation did not translate dbg_byte_packer.sv"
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

        // Unimplemented Ft transport must return a clear error
        let mut ft_cfg = config;
        ft_cfg.transport = DebugTransportChoice::Ft;
        assert!(
            stage_debug_instrumentation(
                &mut tr_cu,
                "alchitry_top",
                Board::Au,
                &ft_cfg,
                &dir.join("au_ft")
            )
            .is_err(),
            "Ft transport should return a clear not-yet-implemented error"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_nine_composable_combinations_translate_and_analyze_cleanly() {
        let root =
            std::env::temp_dir().join(format!("alchitry-debug-9combos-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let flex_modes = [
            FlexibleBufferMode::None,
            FlexibleBufferMode::PowerOfTwo,
            FlexibleBufferMode::ByteExact,
        ];
        let rle_modes = [DebugRleMode::Off, DebugRleMode::Word, DebugRleMode::Byte];

        for flex in flex_modes {
            for rle in rle_modes {
                let case_dir = root.join(format!("{flex:?}_{rle:?}"));
                let src_dir = case_dir.join("source");
                let build_dir = case_dir.join("build");
                fs::create_dir_all(&src_dir).unwrap();
                fs::write(
                    src_dir.join("alchitry_top.luc"),
                    "module alchitry_top (\n    input clk,\n    input rst_n,\n    output led[8]\n) {\n    .clk(clk) {\n        dff ctr[12](#INIT(0))\n    }\n    always {\n        ctr.d = ctr.q + 1\n        led = ctr.q[7:0]\n    }\n}\n",
                )
                .unwrap();
                let alp_path = case_dir.join("combo.alp");
                let alp_text = serde_json::json!({
                    "project": {
                        "type": "V1.4",
                        "projectName": "Combo",
                        "board": "Alchitry Au",
                        "sourceFiles": [
                            { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
                        ],
                        "constraintFiles": []
                    }
                })
                .to_string();
                fs::write(&alp_path, &alp_text).unwrap();

                let mut cfg = DebugConfig {
                    enabled: true,
                    flex_buffer: flex,
                    rle_mode: rle,
                    ram_depth: 256,
                    ..DebugConfig::default()
                };
                cfg.domains.push(DebugProbeDomain {
                    clock: "clk".to_owned(),
                    reset: None,
                    clock_freq_hz: None,
                    signals: vec![DebugProbeSignal {
                        path: "ctr.q".to_owned(),
                        width: Some(12),
                        radix: None,
                        triggerable: true,
                    }],
                });
                cfg.save_sidecar(&alp_path).unwrap();

                let mut ws = Workspace::new_empty();
                ws.load_project(&alp_path, alp_text, &ComponentLibrary::default());
                let prepared = crate::prepare(&mut ws, &build_dir)
                    .unwrap_or_else(|e| panic!("prepare failed for ({flex:?}, {rle:?}): {e}"));
                verify_staged_sv_dir_clean(&prepared.source_directory);

                if flex == FlexibleBufferMode::ByteExact && rle == DebugRleMode::Off {
                    let bp_wrapper =
                        fs::read_to_string(prepared.source_directory.join("dbg_byte_packer.sv"))
                            .expect(
                                "dbg_byte_packer.sv wrapper must be emitted for (ByteExact, Off)",
                            );
                    let top_sv =
                        fs::read_to_string(prepared.source_directory.join("alchitry_top.sv"))
                            .expect("alchitry_top.sv must exist");
                    assert!(
                        top_sv.contains(".PAGE_WORDS(8)") && bp_wrapper.contains("PAGE_WORDS == 8"),
                        "dbg_byte_packer wrapper and alchitry_top.sv must agree on PAGE_WORDS == 8"
                    );
                }
            }
        }

        // Also verify a narrow 4-bit probe pads cleanly to 8 bits in ByteExact mode without truncation
        let narrow_dir = root.join("narrow_byte_exact");
        let narrow_src = narrow_dir.join("source");
        let narrow_build = narrow_dir.join("build");
        fs::create_dir_all(&narrow_src).unwrap();
        fs::write(
            narrow_src.join("alchitry_top.luc"),
            "module alchitry_top (\n    input clk,\n    output led[4]\n) {\n    .clk(clk) {\n        dff ctr[4](#INIT(0))\n    }\n    always {\n        ctr.d = ctr.q + 1\n        led = ctr.q\n    }\n}\n",
        )
        .unwrap();
        let narrow_alp = narrow_dir.join("narrow.alp");
        let narrow_text = serde_json::json!({
            "template": { "name": "Narrow", "description": "Narrow ByteExact test", "boards": ["Alchitry Au"] },
            "project": {
                "type": "V1.3",
                "projectName": "Narrow",
                "board": "Alchitry Au",
                "sourceFiles": [{ "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }],
                "constraintFiles": []
            }
        })
        .to_string();
        fs::write(&narrow_alp, &narrow_text).unwrap();
        let mut narrow_cfg = DebugConfig {
            enabled: true,
            flex_buffer: FlexibleBufferMode::ByteExact,
            rle_mode: DebugRleMode::Off,
            ram_depth: 256,
            ..DebugConfig::default()
        };
        narrow_cfg.domains.push(DebugProbeDomain {
            clock: "clk".to_owned(),
            reset: None,
            clock_freq_hz: None,
            signals: vec![DebugProbeSignal {
                path: "ctr.q".to_owned(),
                width: Some(4),
                radix: None,
                triggerable: true,
            }],
        });
        narrow_cfg.save_sidecar(&narrow_alp).unwrap();
        let mut ws = Workspace::new_empty();
        ws.load_project(&narrow_alp, narrow_text, &ComponentLibrary::default());
        let prepared = crate::prepare(&mut ws, &narrow_build).unwrap();
        verify_staged_sv_dir_clean(&prepared.source_directory);
        let top_sv = fs::read_to_string(prepared.source_directory.join("alchitry_top.sv")).unwrap();
        assert!(top_sv.contains(".WIDTH(8)") && top_sv.contains(".CAPTURE_WIDTH(8)"));

        let _ = fs::remove_dir_all(&root);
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
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "bank[1]".to_owned(), // 2D array indexed -> 4
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "ctr.q[3:1]".to_owned(), // explicit bit slice -> 3
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "cur_pkt".to_owned(), // struct (4 + 8) -> 12
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "worker.sub_cnt".to_owned(), // child instance DFF -> 6
                    width: None,
                    radix: None,
                    triggerable: true,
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
        assert!(prepared.source_directory.join("dbg_reg_bank.sv").is_file());
        assert!(prepared.source_directory.join("dbg_word_rle.sv").is_file());
        assert!(
            prepared
                .source_directory
                .join("dbg_transport_jtag.sv")
                .is_file()
        );
        assert!(prepared.source_directory.join("lucid_globals.sv").is_file());
        assert!(prepared.source_directory.join("bscane2.v").is_file());
        let manifest = load_debug_manifest(&build_dir).unwrap();
        // Legacy `clock_freq_hz` stored in debug.json must not override missing ACF constraints.
        assert_eq!(manifest.clock_freq_hz, None);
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

    #[test]
    fn resolves_clock_freq_from_constraints_and_post_build_timing_or_leaves_unknown() {
        let dir = std::env::temp_dir().join(format!(
            "alchitry_dbg_clk_freq_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&dir);

        // 1. Unconstrained clock -> clock_freq_hz stays None
        let mut config = DebugConfig {
            enabled: true,
            ..DebugConfig::default()
        };
        config.domains.push(DebugProbeDomain {
            clock: "u_pll.clk_25m".to_owned(),
            reset: None,
            clock_freq_hz: None,
            signals: vec![DebugProbeSignal {
                path: "led".to_owned(),
                width: Some(8),
                radix: None,
                triggerable: true,
            }],
        });
        let mut tr = Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module mock_pll (input logic clk_in, output logic clk_25m);\n    assign clk_25m = clk_in;\nendmodule\nmodule alchitry_top (\n    input logic clk,\n    output logic [7:0] led\n);\n    logic u_pll_clk_25m;\n    mock_pll u_pll (.clk_in(clk), .clk_25m(u_pll_clk_25m));\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };
        let staged = stage_debug_instrumentation_with_library(
            &mut tr,
            &mut [],
            &[],
            "alchitry_top",
            Board::Au,
            &config,
            &dir,
            &ComponentLibrary::default(),
            None,
        )
        .unwrap()
        .expect("staged");
        assert_eq!(staged.manifest.clock_freq_hz, None);

        // 2. Post-build timing resolves generated clock `clk_25m` (period 40 ns -> 25 MHz)
        let mut timing = crate::TimingSummary::default();
        timing.clocks.push(crate::ClockTiming {
            name: "alchitry_dbg_tck".to_owned(),
            period_ns: Some(33.333),
            wns_ns: None,
            tns_ns: None,
            whs_ns: None,
            ths_ns: None,
            failing_endpoints: None,
            total_endpoints: None,
            achieved_mhz: None,
            constraints_met: true,
        });
        timing.clocks.push(crate::ClockTiming {
            name: "u_pll/clk_25m".to_owned(),
            period_ns: Some(40.0),
            wns_ns: None,
            tns_ns: None,
            whs_ns: None,
            ths_ns: None,
            failing_endpoints: None,
            total_endpoints: None,
            achieved_mhz: None,
            constraints_met: true,
        });
        update_manifest_clock_freq_from_timing(&dir, &timing);
        let updated = load_debug_manifest(&dir).unwrap();
        assert_eq!(updated.clock_freq_hz, Some(25_000_000));

        // 3. Constraint-provided frequency is resolved directly from ACF and persisted during staging
        let mut ws = Workspace::new_empty();
        ws.set_board(Some(Board::Au));
        ws.upsert_file(
            "constraint/alchitry.acf",
            "STANDARD(LVCMOS33) {\n    pin clk CLOCK FREQUENCY(100MHz)\n    pin rst_n RESET\n}\n",
            FileRole::Source,
        )
        .unwrap();
        let acf_constraints = ws.constraint_set();
        assert_eq!(
            resolve_clock_freq_from_constraints("clk", &acf_constraints),
            Some(100_000_000)
        );
        assert_eq!(
            resolve_clock_freq_from_constraints("rst_n", &acf_constraints),
            None
        );

        let dir2 = dir.join("constrained");
        let mut tr2 = Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    output logic [7:0] led\n);\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };
        config.domains[0].clock = "clk".to_owned();
        let resolved_hz = resolve_clock_freq_from_constraints("clk", &acf_constraints);
        let staged2 = stage_debug_instrumentation_with_library(
            &mut tr2,
            &mut [],
            &[],
            "alchitry_top",
            Board::Au,
            &config,
            &dir2,
            &ComponentLibrary::default(),
            resolved_hz,
        )
        .unwrap()
        .expect("staged2");
        assert_eq!(staged2.manifest.clock_freq_hz, Some(100_000_000));

        // 4. Timing resolution disambiguates hierarchy separators and rejects ambiguous/unrelated clocks
        let make_clk = |name: &str, period_ns: f64| crate::ClockTiming {
            name: name.to_owned(),
            period_ns: Some(period_ns),
            wns_ns: None,
            tns_ns: None,
            whs_ns: None,
            ths_ns: None,
            failing_endpoints: None,
            total_endpoints: None,
            achieved_mhz: None,
            constraints_met: true,
        };
        let timing_hier = crate::TimingSummary {
            clocks: vec![
                make_clk("clk_out1", 10.0),         // 100 MHz (unrelated top-level)
                make_clk("u_pll_b/clk_out1", 40.0), // 25 MHz (exact normalized match)
            ],
            ..Default::default()
        };
        assert_eq!(
            resolve_clock_freq_from_timing("u_pll_b.clk_out1", &timing_hier),
            Some(25_000_000)
        );

        let timing_unqualified = crate::TimingSummary {
            clocks: vec![make_clk("sys_clk", 20.0), make_clk("mem_clk", 5.0)],
            ..Default::default()
        };
        assert_eq!(
            resolve_clock_freq_from_timing("clk", &timing_unqualified),
            None
        );

        let timing_ambiguous = crate::TimingSummary {
            clocks: vec![
                make_clk("pll_a/clk_out1", 40.0),
                make_clk("pll_b/clk_out1", 20.0),
            ],
            ..Default::default()
        };
        assert_eq!(
            resolve_clock_freq_from_timing("pll_c.clk_out1", &timing_ambiguous),
            None
        );

        // Wrapper-inserted intermediate levels (`u_pll/inst/clk_25m`, `top/u_pll/inst/clk_25m`)
        // still resolve when parent hierarchy matches on `/` boundaries, while unrelated
        // hierarchical signals (`reset_cond.clk` vs `clk`, `pll_c.clk_out1` vs single
        // `pll_a/clk_out1` or `pll_a/inst/clk_out1`) must NOT falsely match.
        let timing_wrapped = crate::TimingSummary {
            clocks: vec![
                make_clk("clk", 10.0),
                make_clk("u_pll/inst/clk_25m", 40.0),
                make_clk("top/u_pll2/inst/clk_50m", 20.0),
                make_clk("pll_a/clk_out1", 40.0),
            ],
            ..Default::default()
        };
        assert_eq!(
            resolve_clock_freq_from_timing("u_pll.clk_25m", &timing_wrapped),
            Some(25_000_000)
        );
        assert_eq!(
            resolve_clock_freq_from_timing("u_pll2.clk_50m", &timing_wrapped),
            Some(50_000_000)
        );
        assert_eq!(
            resolve_clock_freq_from_timing("reset_cond.clk", &timing_wrapped),
            None
        );
        assert_eq!(
            resolve_clock_freq_from_timing("pll_c.clk_out1", &timing_wrapped),
            None
        );
        assert_eq!(
            resolve_clock_freq_from_timing("pll.clk_25m", &timing_wrapped),
            None
        );

        // 5. Read-only `read_build_reports` must not mutate debug_manifest.json on disk,
        //    even when a nextpnr report is present.
        let dir3 = dir.join("nextpnr_ro");
        let mut tr3 = Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    output logic [7:0] led\n);\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        };
        let staged3 = stage_debug_instrumentation_with_library(
            &mut tr3,
            &mut [],
            &[],
            "alchitry_top",
            Board::Cu,
            &config,
            &dir3,
            &ComponentLibrary::default(),
            None,
        )
        .unwrap()
        .expect("staged3");
        assert_eq!(staged3.manifest.clock_freq_hz, None);
        fs::write(
            dir3.join("alchitry_nextpnr.json"),
            r#"{"fmax":{"clk":{"achieved":120.0,"constraint":100.0}},"utilization":{}}"#,
        )
        .unwrap();
        let reports = crate::read_build_reports(&dir3, Board::Cu, None);
        assert!(reports.timing.is_some());
        assert_eq!(load_debug_manifest(&dir3).unwrap().clock_freq_hz, None);
        // Explicit post-build update (called by `run_prepared`) populates the manifest from nextpnr timing.
        update_manifest_clock_freq_from_timing(&dir3, reports.timing.as_ref().unwrap());
        assert_eq!(
            load_debug_manifest(&dir3).unwrap().clock_freq_hz,
            Some(100_000_000)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn verify_staged_sv_dir_clean(source_dir: &Path) {
        let mut sources = Vec::new();
        let mut headers = Vec::new();
        let mut next_id = 1u32;
        for entry in fs::read_dir(source_dir).unwrap() {
            let path = entry.unwrap().path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default();
            if matches!(ext, "sv" | "v") {
                let text = fs::read_to_string(&path).unwrap();
                sources.push(SvSource {
                    file: alchitry_diagnostics::FileId(next_id),
                    path,
                    text,
                });
                next_id += 1;
            } else if matches!(ext, "svh" | "vh") {
                let text = fs::read_to_string(&path).unwrap();
                headers.push(SvSource {
                    file: alchitry_diagnostics::FileId(next_id),
                    path,
                    text,
                });
                next_id += 1;
            }
        }
        // Known Xilinx primitive used by dbg_transport_jtag
        let mut options = sv_adapter::SvOptions::default();
        options.known_modules.push("BSCANE2".to_owned());
        let analysis = sv_adapter::analyze(&sources, &headers, &options);
        let errors: Vec<_> = analysis
            .diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "staged SV/Verilog files in {} have analysis errors: {errors:#?}",
            source_dir.display()
        );
    }

    #[test]
    fn prepare_instruments_pure_sv_project_with_svh_include_in_place() {
        let root =
            std::env::temp_dir().join(format!("alchitry-debug-pure-sv-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let proj_dir = root.join("project");
        let src_dir = proj_dir.join("source");
        let build_dir = proj_dir.join("build");
        fs::create_dir_all(&src_dir).unwrap();

        fs::write(src_dir.join("defs.svh"), "`define LED_W 8\n").unwrap();
        fs::write(
            src_dir.join("sub_counter.sv"),
            r#"module sub_counter #(
    parameter int W = 8
) (
    input  logic         clk,
    output logic [W-1:0] count_out
);
    logic signed [W-1:0] signed_acc;
    always_ff @(posedge clk) begin
        signed_acc <= signed_acc + 1;
    end
    assign count_out = signed_acc;
endmodule
"#,
        )
        .unwrap();
        fs::write(
            src_dir.join("alchitry_top.sv"),
            r#"`include "defs.svh"
module alchitry_top (
    input  logic              clk,
    input  logic              rst_n,
    output logic [`LED_W-1:0] led
);
    logic [7:0] c_out;
    sub_counter #(.W(8)) u_cnt (
        .clk(clk),
        .count_out(c_out)
    );
    assign led = c_out;
endmodule
"#,
        )
        .unwrap();

        let alp_path = proj_dir.join("sv_demo.alp");
        let alp_text = serde_json::json!({
            "project": {
                "type": "V1.3",
                "projectName": "SvDemo",
                "board": "Alchitry Au",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/defs.svh" } },
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.sv" }, "top": true },
                    { "file": { "type": "DiskFile", "path": "source/sub_counter.sv" } }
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
            clock_freq_hz: None,
            signals: vec![
                DebugProbeSignal {
                    path: "led".to_owned(),
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "u_cnt.signed_acc".to_owned(),
                    width: None,
                    radix: None,
                    triggerable: true,
                },
            ],
        });
        cfg.save_sidecar(&alp_path).unwrap();

        let mut ws = Workspace::new_empty();
        ws.load_project(&alp_path, alp_text, &ComponentLibrary::default());

        let prepared = crate::prepare(&mut ws, &build_dir).unwrap();
        // Header keeps its original relative name so `include "defs.svh"` resolves cleanly.
        assert!(prepared.source_directory.join("defs.svh").is_file());
        // No duplicate top/sub SV files staged (user files mutated in place).
        let sv_entries: Vec<String> = fs::read_dir(&prepared.source_directory)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        let top_matches: Vec<&String> = sv_entries
            .iter()
            .filter(|n| n.ends_with("alchitry_top.sv"))
            .collect();
        assert_eq!(
            top_matches.len(),
            1,
            "expected exactly 1 staged alchitry_top.sv, found {top_matches:?}"
        );

        let manifest = load_debug_manifest(&build_dir).unwrap();
        assert_eq!(manifest.signals.len(), 2);
        assert_eq!(manifest.signals[0].width, 8);
        assert_eq!(manifest.signals[0].radix, None);
        assert_eq!(manifest.signals[1].width, 8);
        assert_eq!(manifest.signals[1].radix.as_deref(), Some("signed"));

        verify_staged_sv_dir_clean(&prepared.source_directory);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_instruments_four_level_sv_lucid_sv_lucid_hierarchy() {
        let root = std::env::temp_dir().join(format!(
            "alchitry-debug-4level-mixed-e2e-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let proj_dir = root.join("project");
        let src_dir = proj_dir.join("source");
        let build_dir = proj_dir.join("build");
        fs::create_dir_all(&src_dir).unwrap();

        // Level 4 (innermost): Lucid
        fs::write(
            src_dir.join("inner_lucid.luc"),
            r#"module inner_lucid #(
    W = 6 : W > 0
)(
    input clk,
    output val[W]
) {
    .clk(clk) {
        dff acc[W](#INIT(0))
    }
    always {
        acc.d = acc.q + 1
        val = acc.q
    }
}
"#,
        )
        .unwrap();

        // Level 3: SV wrapping inner_lucid
        fs::write(
            src_dir.join("mid_sv.sv"),
            r#"module mid_sv #(
    parameter int W = 6
) (
    input  logic         clk,
    output logic [W-1:0] y
);
    logic [W-1:0] leaf_val;
    logic signed [W-1:0] mid_s;
    inner_lucid #(.W(W)) u_leaf (
        .clk(clk),
        .val(leaf_val)
    );
    assign mid_s = leaf_val;
    assign y = leaf_val;
endmodule
"#,
        )
        .unwrap();

        // Level 2: Lucid wrapping mid_sv
        fs::write(
            src_dir.join("outer_lucid.luc"),
            r#"module outer_lucid (
    input clk,
    output out_bus[6]
) {
    .clk(clk) {
        dff stage_reg[6](#INIT(0))
        mid_sv u_mid(#W(6))
    }
    always {
        stage_reg.d = u_mid.y
        out_bus = stage_reg.q
    }
}
"#,
        )
        .unwrap();

        // Level 1 (top): SV wrapping outer_lucid
        fs::write(
            src_dir.join("alchitry_top.sv"),
            r#"module alchitry_top (
    input  logic       clk,
    output logic [7:0] led
);
    logic [5:0] inner_out;
    outer_lucid u_outer (
        .clk(clk),
        .out_bus(inner_out)
    );
    assign led = {2'b0, inner_out};
endmodule
"#,
        )
        .unwrap();

        let alp_path = proj_dir.join("mixed4.alp");
        let alp_text = serde_json::json!({
            "project": {
                "type": "V1.3",
                "projectName": "Mixed4",
                "board": "Alchitry Au",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.sv" }, "top": true },
                    { "file": { "type": "DiskFile", "path": "source/outer_lucid.luc" } },
                    { "file": { "type": "DiskFile", "path": "source/mid_sv.sv" } },
                    { "file": { "type": "DiskFile", "path": "source/inner_lucid.luc" } }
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
            clock_freq_hz: None,
            signals: vec![
                DebugProbeSignal {
                    path: "led".to_owned(),
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "u_outer.stage_reg.q".to_owned(),
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "u_outer.u_mid.mid_s".to_owned(),
                    width: None,
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "u_outer.u_mid.u_leaf.acc.q".to_owned(),
                    width: None,
                    radix: None,
                    triggerable: true,
                },
            ],
        });
        cfg.save_sidecar(&alp_path).unwrap();

        let mut ws = Workspace::new_empty();
        ws.load_project(&alp_path, alp_text, &ComponentLibrary::default());

        let prepared = crate::prepare(&mut ws, &build_dir).unwrap();
        let manifest = load_debug_manifest(&build_dir).unwrap();
        assert_eq!(manifest.signals.len(), 4);
        assert_eq!(manifest.signals[0].width, 8);
        assert_eq!(manifest.signals[1].width, 6);
        assert_eq!(manifest.signals[2].width, 6);
        assert_eq!(manifest.signals[2].radix.as_deref(), Some("signed"));
        assert_eq!(manifest.signals[3].width, 6);

        verify_staged_sv_dir_clean(&prepared.source_directory);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_clock_freq_falls_back_to_native_xdc_and_sdc_clocks() {
        let empty = alchitry_constraints::ConstraintSet::default();
        let native = alchitry_constraints::parse_native_clock_constraints(
            "create_clock -name sys_clk -period 12.5 [get_ports {clk_in}]\n\
             create_clock -period 20.0 [get_ports aux_clk]\n",
        );

        assert_eq!(
            super::resolve_clock_freq_from_constraints_and_native("clk_in", &empty, &native),
            Some(80_000_000)
        );
        assert_eq!(
            super::resolve_clock_freq_from_constraints_and_native("sys_clk", &empty, &native),
            Some(80_000_000)
        );
        assert_eq!(
            super::resolve_clock_freq_from_constraints_and_native("aux_clk", &empty, &native),
            Some(50_000_000)
        );
        assert_eq!(
            super::resolve_clock_freq_from_constraints_and_native("missing", &empty, &native),
            None
        );
    }

    #[test]
    fn prepare_injects_cu_spi_ports_and_pcf_constraints() {
        let root =
            std::env::temp_dir().join(format!("alchitry-debug-cu-spi-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let proj_dir = root.join("project");
        let src_dir = proj_dir.join("source");
        let build_dir = proj_dir.join("build");
        fs::create_dir_all(&src_dir).unwrap();

        fs::write(
            src_dir.join("alchitry_top.luc"),
            r#"module alchitry_top (
    input clk,
    output led[8]
) {
    .clk(clk) {
        dff cnt[8](#INIT(0))
    }
    always {
        cnt.d = cnt.q + 1
        led = cnt.q
    }
}
"#,
        )
        .unwrap();

        let alp_path = proj_dir.join("cu_spi.alp");
        let alp_text = serde_json::json!({
            "project": {
                "type": "V1.3",
                "projectName": "CuSpi",
                "board": "Alchitry Cu",
                "sourceFiles": [
                    { "file": { "type": "DiskFile", "path": "source/alchitry_top.luc" }, "top": true }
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
            signals: vec![DebugProbeSignal {
                path: "cnt.q".to_owned(),
                width: None,
                radix: None,
                triggerable: true,
            }],
        });
        cfg.save_sidecar(&alp_path).unwrap();

        let mut ws = Workspace::new_empty();
        ws.load_project(&alp_path, alp_text, &ComponentLibrary::default());

        let prepared = crate::prepare(&mut ws, &build_dir).unwrap();
        let manifest = load_debug_manifest(&build_dir).unwrap();
        assert_eq!(manifest.transport, DebugTransportChoice::Spi);

        let top_sv = fs::read_to_string(prepared.source_directory.join("alchitry_top.sv")).unwrap();
        assert!(
            top_sv.contains("input wire dbg_sck"),
            "missing dbg_sck:\n{top_sv}"
        );
        assert!(
            top_sv.contains("input wire dbg_mosi"),
            "missing dbg_mosi:\n{top_sv}"
        );
        assert!(
            top_sv.contains("output wire dbg_miso"),
            "missing dbg_miso:\n{top_sv}"
        );
        assert!(
            top_sv.contains("input wire dbg_cs_n"),
            "missing dbg_cs_n:\n{top_sv}"
        );

        let spi_pcf =
            fs::read_to_string(prepared.constraint_directory.join("alchitry_debug_spi.pcf"))
                .expect("expected alchitry_debug_spi.pcf to be generated for Alchitry Cu");
        assert!(
            spi_pcf.contains("set_io dbg_sck P12"),
            "unexpected PCF:\n{spi_pcf}"
        );
        assert!(
            spi_pcf.contains("set_io dbg_mosi M11"),
            "unexpected PCF:\n{spi_pcf}"
        );
        assert!(
            spi_pcf.contains("set_io dbg_miso P11"),
            "unexpected PCF:\n{spi_pcf}"
        );
        assert!(
            spi_pcf.contains("set_io dbg_cs_n P13"),
            "unexpected PCF:\n{spi_pcf}"
        );

        verify_staged_sv_dir_clean(&prepared.source_directory);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inject_top_spi_ports_skips_comments_and_existing_ports() {
        let mut files = vec![StagedSvFile {
            staged_name: "alchitry_top.sv".to_owned(),
            path: PathBuf::from("alchitry_top.sv"),
            text: concat!(
                "// module alchitry_top (input wire fake);\n",
                "/* module alchitry_top (input wire fake2); */\n",
                "module alchitry_top (\n",
                "    input wire clk,\n",
                "    input wire dbg_sck\n",
                ");\n",
                "endmodule\n"
            )
            .to_owned(),
        }];

        let injected = inject_top_spi_ports(&mut files, "alchitry_top");
        assert_eq!(injected, vec!["dbg_mosi", "dbg_miso", "dbg_cs_n"]);
        assert_eq!(files[0].text.matches("dbg_sck").count(), 1);
        assert!(files[0].text.contains("input wire dbg_mosi"));
        assert!(files[0].text.contains("output wire dbg_miso"));
        assert!(files[0].text.contains("input wire dbg_cs_n"));
    }

    #[test]
    fn stages_partial_trigger_subset_and_bypasses_trigger_when_none_triggerable() {
        let make_translation = || {
            Translation {
            files: vec![SvFile {
                name: "alchitry_top.sv".into(),
                text: "module alchitry_top (\n    input logic clk,\n    input logic rst,\n    output logic [7:0] led,\n    input logic [3:0] sw,\n    output logic [1:0] flags\n);\nendmodule\n"
                    .into(),
            }],
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
            hls_reports: Vec::new(),
        }
        };

        let dir = std::env::temp_dir().join(format!(
            "alchitry-debug-trig-subset-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);

        // 1. Partial trigger subset: led[7:0] (not triggerable), sw[3:0] (trig), flags[1:0] (trig) -> TW = 6
        let mut partial_cfg = DebugConfig {
            enabled: true,
            flex_buffer: FlexibleBufferMode::None,
            rle_mode: DebugRleMode::Off,
            enable_streaming: false,
            enable_decimation: false,
            enable_holdoff: false,
            ..DebugConfig::default()
        };
        partial_cfg.domains.push(DebugProbeDomain {
            clock: "clk".to_owned(),
            clock_freq_hz: Some(100_000_000),
            reset: Some("rst".to_owned()),
            signals: vec![
                DebugProbeSignal {
                    path: "led".to_owned(),
                    width: Some(8),
                    radix: None,
                    triggerable: false,
                },
                DebugProbeSignal {
                    path: "sw".to_owned(),
                    width: Some(4),
                    radix: None,
                    triggerable: true,
                },
                DebugProbeSignal {
                    path: "flags".to_owned(),
                    width: Some(2),
                    radix: None,
                    triggerable: true,
                },
            ],
        });
        let mut tr_partial = make_translation();
        let staged_partial = stage_debug_instrumentation(
            &mut tr_partial,
            "alchitry_top",
            Board::Cu,
            &partial_cfg,
            &dir.join("partial"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(staged_partial.manifest.probe_width, 14);
        assert_eq!(staged_partial.manifest.trigger_width, 6);
        assert_eq!(
            staged_partial.manifest.capabilities
                & (alchitry_project::CAP_STREAMING
                    | alchitry_project::CAP_DECIMATION
                    | alchitry_project::CAP_HOLDOFF),
            0
        );
        let top_partial = &tr_partial.files[0].text;
        assert!(top_partial.contains(".TRIGGER_WIDTH(6)"));
        assert!(top_partial.contains(".TRIG_WIDTH(6)"));
        assert!(top_partial.contains(".ENABLE_STREAMING(0)"));
        assert!(top_partial.contains(".ENABLE_DECIMATION(0)"));
        assert!(top_partial.contains(".ENABLE_HOLDOFF(0)"));
        assert!(
            top_partial.contains(
                "wire [6-1:0] __alchitry_dbg_trig_bus = {__alchitry_dbg_bus[13:12], __alchitry_dbg_bus[11:8]};"
            ),
            "unexpected trig bus:\n{top_partial}"
        );

        // 2. Zero triggerable signals (even with enable_holdoff=true) -> dbg_trigger_basic omitted,
        //    CAP_HOLDOFF stripped, and both top glue & monomorphized dbg_reg_bank wrapper use ENABLE_HOLDOFF == 0!
        let mut zero_cfg = partial_cfg.clone();
        zero_cfg.enable_holdoff = true;
        for s in &mut zero_cfg.domains[0].signals {
            s.triggerable = false;
        }
        let mut tr_zero = make_translation();
        let staged_zero = stage_debug_instrumentation(
            &mut tr_zero,
            "alchitry_top",
            Board::Cu,
            &zero_cfg,
            &dir.join("zero"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(staged_zero.manifest.trigger_width, 0);
        assert_eq!(
            staged_zero.manifest.capabilities & alchitry_project::CAP_HOLDOFF,
            0,
            "CAP_HOLDOFF must be stripped when trigger_width == 0"
        );
        assert!(
            !staged_zero
                .instrumented
                .required_components
                .contains(&"Debug/dbg_trigger_basic.luc")
        );
        let top_zero = &tr_zero.files[0].text;
        assert!(top_zero.contains(".TRIGGER_WIDTH(0)"));
        assert!(top_zero.contains(".ENABLE_HOLDOFF(0)"));
        assert!(!top_zero.contains("dbg_trigger_basic"));
        assert!(top_zero.contains("wire __alchitry_dbg_trig_fire = 1'b0;"));
        let reg_bank_sv = tr_zero
            .files
            .iter()
            .find(|f| f.name.ends_with("dbg_reg_bank.sv"))
            .expect("monomorphized dbg_reg_bank.sv staged");
        assert!(
            reg_bank_sv.text.contains("ENABLE_HOLDOFF == 0"),
            "monomorphized dbg_reg_bank.sv must dispatch on ENABLE_HOLDOFF == 0 when TW == 0:\n{}",
            reg_bank_sv.text
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
