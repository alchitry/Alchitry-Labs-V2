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
    Translation,
    debug_instrument::{
        debugger_external_instances, recommended_cfg_fifo_depth, required_debugger_components,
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

    let profile = config.profile.resolve_for_board(board);
    let transport = config.transport.resolve_for_board(board);
    if board.family() == FpgaFamily::Ice40 && matches!(transport, DebugTransportChoice::Jtag) {
        return Err(format!(
            "JTAG BSCAN hardware debugger transport is not supported on iCE40 board `{}`",
            board.name()
        ));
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
    let clock_freq_hz = resolved_clock_freq_hz.filter(|&hz| hz > 0);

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
        let bus_expr = if probe_width > raw_total {
            let pad = probe_width - raw_total;
            if ctx.bus_expr.starts_with('{') && ctx.bus_expr.ends_with('}') {
                format!("{{{pad}'d0, {}}}", &ctx.bus_expr[1..ctx.bus_expr.len() - 1])
            } else {
                format!("{{{pad}'d0, {}}}", ctx.bus_expr)
            }
        } else {
            ctx.bus_expr.to_owned()
        };

        let hash_lo = (schema_hash & 0xFFFF_FFFF) as u32;
        let hash_hi = ((schema_hash >> 32) & 0xFFFF_FFFF) as u32;
        let clk_sv = ctx.clk_sv;
        let rst_sv = ctx.rst_sv;

        let core_inst = match inst_profile {
            InstrumentProfile::Simple => format!(
                "    dbg_core_simple #(\n        .PROBE_WIDTH({probe_width}),\n        .RAM_DEPTH({ram_depth}),\n        .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n        .SCHEMA_HASH_HI(32'h{hash_hi:08X})\n    ) __alchitry_dbg_core (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .data(__alchitry_dbg_bus),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
            ),
            InstrumentProfile::Balanced => format!(
                "    dbg_core_balanced #(\n        .PROBE_WIDTH({probe_width}),\n        .RAM_DEPTH({ram_depth}),\n        .TAG_WIDTH({}),\n        .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n        .SCHEMA_HASH_HI(32'h{hash_hi:08X})\n    ) __alchitry_dbg_core (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .data(__alchitry_dbg_bus),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n",
                ram_width.saturating_sub(probe_width).clamp(4, 16)
            ),
            InstrumentProfile::Full => format!(
                "    dbg_core_full #(\n        .PROBE_WIDTH({probe_width}),\n        .CAPTURE_WIDTH({capture_width}),\n        .RAM_WIDTH({ram_width}),\n        .RAM_DEPTH({ram_depth}),\n        .PAGE_WORDS({page_words}),\n        .SCHEMA_HASH_LO(32'h{hash_lo:08X}),\n        .SCHEMA_HASH_HI(32'h{hash_hi:08X})\n    ) __alchitry_dbg_core (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .data(__alchitry_dbg_bus),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
            ),
        };

        let cfg_fifo_depth = recommended_cfg_fifo_depth(inst_profile, probe_width);
        let transport_inst = match inst_transport {
            InstrumentTransport::Jtag { chain } => format!(
                "    dbg_transport_jtag #(\n        .JTAG_CHAIN({chain}),\n        .CFG_FIFO_DEPTH({cfg_fifo_depth})\n    ) __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
            ),
            InstrumentTransport::Spi => format!(
                "    dbg_transport_spi __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .sck(dbg_sck),\n        .mosi(dbg_mosi),\n        .miso(dbg_miso),\n        .cs_n(dbg_cs_n),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
            ),
            InstrumentTransport::Ft => format!(
                "    dbg_transport_ft __alchitry_dbg_transport (\n        .clk({clk_sv}),\n        .rst({rst_sv}),\n        .ft_rxf_n(ft_rxf_n),\n        .ft_txe_n(ft_txe_n),\n        .ft_rd_n(ft_rd_n),\n        .ft_wr_n(ft_wr_n),\n        .ft_data_in(ft_data_in),\n        .ft_data_out(ft_data_out),\n        .ft_oe(ft_oe),\n        .reg_req(__alchitry_dbg_reg_req),\n        .reg_resp(__alchitry_dbg_reg_resp),\n        .cfg_shift(__alchitry_dbg_cfg_shift),\n        .stream_out(__alchitry_dbg_stream_out),\n        .stream_ready(__alchitry_dbg_stream_ready)\n    );\n"
            ),
        };

        let (t_req, t_resp, t_cfg, t_stream) = if has_dbg_globals && !ctx.top_is_dot_v {
            (
                "lucid_globals::T_DbgDefs_reg_req",
                "lucid_globals::T_DbgDefs_reg_resp",
                "lucid_globals::T_DbgDefs_cfg_shift",
                "lucid_globals::T_DbgDefs_stream_out",
            )
        } else {
            ("wire [41:0]", "wire [32:0]", "wire [1:0]", "wire [52:0]")
        };

        Ok(format!(
            "\n    // --- Alchitry In-Chip Hardware Debugger Auto-Instrumentation ---\n    wire [{probe_width}-1:0] __alchitry_dbg_bus;\n    assign __alchitry_dbg_bus = {bus_expr};\n    {t_req} __alchitry_dbg_reg_req;\n    {t_resp} __alchitry_dbg_reg_resp;\n    {t_cfg} __alchitry_dbg_cfg_shift;\n    {t_stream} __alchitry_dbg_stream_out;\n    wire __alchitry_dbg_stream_ready;\n{core_inst}{transport_inst}"
        ))
    };

    apply_sv_instrumentation(&mut unified_files, &plan, &build_top_glue)?;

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
        probe_width,
        capture_width,
        required_components: required,
    };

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

        // iCE40 (Cu) -> Auto resolves to Simple + Spi (no Vivado XDC)
        let cu_dir = dir.join("cu");
        let mut tr_cu = make_translation();
        let staged_cu =
            stage_debug_instrumentation(&mut tr_cu, "alchitry_top", Board::Cu, &config, &cu_dir)
                .unwrap()
                .expect("expected staged debug artifacts for Cu");
        assert_eq!(staged_cu.manifest.profile, ResolvedDebugProfile::Simple);
        assert_eq!(staged_cu.manifest.transport, DebugTransportChoice::Spi);
        assert!(staged_cu.xdc_path.is_none());
        assert!(tr_cu.files[0].text.contains("dbg_core_simple"));
        assert!(tr_cu.files[0].text.contains("dbg_transport_spi"));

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
                },
                DebugProbeSignal {
                    path: "u_cnt.signed_acc".to_owned(),
                    width: None,
                    radix: None,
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
                },
                DebugProbeSignal {
                    path: "u_outer.stage_reg.q".to_owned(),
                    width: None,
                    radix: None,
                },
                DebugProbeSignal {
                    path: "u_outer.u_mid.mid_s".to_owned(),
                    width: None,
                    radix: None,
                },
                DebugProbeSignal {
                    path: "u_outer.u_mid.u_leaf.acc.q".to_owned(),
                    width: None,
                    radix: None,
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
}
