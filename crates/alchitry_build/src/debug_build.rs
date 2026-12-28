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
    SvFile,
    debug_instrument::{
        find_child_module_type, required_debugger_components, resolve_sv_signal_in_module_with_sv,
    },
};

fn eval_sv_const_expr(expr: &str) -> Option<i64> {
    fn parse_expr(tokens: &[u8], pos: &mut usize) -> Option<i64> {
        let mut lhs = parse_term(tokens, pos)?;
        loop {
            skip_ws(tokens, pos);
            match tokens.get(*pos).copied() {
                Some(b'+') => {
                    *pos += 1;
                    lhs = lhs.checked_add(parse_term(tokens, pos)?)?;
                }
                Some(b'-') => {
                    *pos += 1;
                    lhs = lhs.checked_sub(parse_term(tokens, pos)?)?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(tokens: &[u8], pos: &mut usize) -> Option<i64> {
        let mut lhs = parse_factor(tokens, pos)?;
        loop {
            skip_ws(tokens, pos);
            match tokens.get(*pos).copied() {
                Some(b'*') => {
                    *pos += 1;
                    lhs = lhs.checked_mul(parse_factor(tokens, pos)?)?;
                }
                Some(b'/') => {
                    *pos += 1;
                    let rhs = parse_factor(tokens, pos)?;
                    if rhs == 0 {
                        return None;
                    }
                    lhs = lhs.checked_div(rhs)?;
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_factor(tokens: &[u8], pos: &mut usize) -> Option<i64> {
        skip_ws(tokens, pos);
        match tokens.get(*pos).copied()? {
            b'(' => {
                *pos += 1;
                let val = parse_expr(tokens, pos)?;
                skip_ws(tokens, pos);
                if tokens.get(*pos).copied() != Some(b')') {
                    return None;
                }
                *pos += 1;
                Some(val)
            }
            b'+' => {
                *pos += 1;
                parse_factor(tokens, pos)
            }
            b'-' => {
                *pos += 1;
                parse_factor(tokens, pos)?.checked_neg()
            }
            b if b.is_ascii_digit() => {
                let start = *pos;
                while *pos < tokens.len()
                    && (tokens[*pos].is_ascii_alphanumeric()
                        || tokens[*pos] == b'_'
                        || tokens[*pos] == b'\'')
                {
                    *pos += 1;
                }
                let raw = std::str::from_utf8(&tokens[start..*pos]).ok()?;
                let clean = raw.replace('_', "");
                if let Some((_, after_quote)) = clean.split_once('\'') {
                    let after_s = after_quote
                        .strip_prefix('s')
                        .or_else(|| after_quote.strip_prefix('S'))
                        .unwrap_or(after_quote);
                    if let Some(hex) = after_s
                        .strip_prefix('h')
                        .or_else(|| after_s.strip_prefix('H'))
                    {
                        i64::from_str_radix(hex, 16).ok()
                    } else if let Some(bin) = after_s
                        .strip_prefix('b')
                        .or_else(|| after_s.strip_prefix('B'))
                    {
                        i64::from_str_radix(bin, 2).ok()
                    } else {
                        let dec = after_s
                            .strip_prefix('d')
                            .or_else(|| after_s.strip_prefix('D'))
                            .unwrap_or(after_s);
                        dec.parse::<i64>().ok()
                    }
                } else {
                    clean.parse::<i64>().ok()
                }
            }
            _ => None,
        }
    }

    fn skip_ws(tokens: &[u8], pos: &mut usize) {
        while *pos < tokens.len() && tokens[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
    }

    let bytes = expr.as_bytes();
    let mut pos = 0;
    let val = parse_expr(bytes, &mut pos)?;
    skip_ws(bytes, &mut pos);
    (pos == bytes.len()).then_some(val)
}

fn find_mod_sv<'a>(translation: &'a Translation, sv_mod: &str) -> Option<&'a str> {
    let target_file = format!("{sv_mod}.sv");
    let pat_space = format!("module {sv_mod} ");
    let pat_paren = format!("module {sv_mod}(");
    let pat_hash = format!("module {sv_mod}#");
    translation
        .files
        .iter()
        .find(|f| {
            f.name == target_file
                || f.text.contains(&pat_space)
                || f.text.contains(&pat_paren)
                || f.text.contains(&pat_hash)
        })
        .map(|f| f.text.as_str())
}

fn find_ident_outside_brackets(line: &str, ident: &str) -> Option<usize> {
    let is_ident_byte = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let bytes = line.as_bytes();
    let mut bracket_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            _ if bracket_depth == 0 && line[i..].starts_with(ident) => {
                let end = i + ident.len();
                let before_ok = i == 0 || !is_ident_byte(bytes[i - 1]);
                let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
                if before_ok && after_ok {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn parse_packed_dims_before(prefix: &str) -> Vec<u32> {
    let mut dims = Vec::new();
    let bytes = prefix.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let start = i + 1;
            let mut depth = 1usize;
            i += 1;
            while i < bytes.len() && depth > 0 {
                match bytes[i] {
                    b'[' => depth += 1,
                    b']' => depth -= 1,
                    _ => {}
                }
                i += 1;
            }
            if depth == 0 {
                let inner = &prefix[start..i - 1];
                if let Some((msb_s, lsb_s)) = inner.split_once(':')
                    && let (Some(msb), Some(lsb)) =
                        (eval_sv_const_expr(msb_s), eval_sv_const_expr(lsb_s))
                {
                    let w = (msb - lsb).unsigned_abs() as u32 + 1;
                    dims.push(w.max(1));
                }
            }
        } else {
            i += 1;
        }
    }
    dims
}

fn lookup_sv_decl_packed_dims(mod_sv: &str, sv_ident: &str) -> Option<Vec<u32>> {
    let decl_keywords = ["input", "output", "inout", "logic", "wire", "reg"];
    for raw_line in mod_sv.lines() {
        let line = raw_line.split("//").next().unwrap_or(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let first_word = line
            .split(|c: char| c.is_ascii_whitespace() || c == '[')
            .next()
            .unwrap_or("");
        if !decl_keywords.contains(&first_word) {
            continue;
        }
        if let Some(ident_pos) = find_ident_outside_brackets(line, sv_ident) {
            return Some(parse_packed_dims_before(&line[..ident_pos]));
        }
    }
    None
}

fn infer_signal_width_from_translation(
    translation: &Translation,
    top_module: &str,
    lucid_path: &str,
) -> Option<u32> {
    let mut curr_mod = top_module.to_owned();
    let mut rem = lucid_path.trim();
    let mut depth = 0usize;
    while let Some((inst_cand, rest)) = rem.split_once('.') {
        if depth > 32 || inst_cand.contains('[') {
            break;
        }
        let mod_sv = find_mod_sv(translation, &curr_mod)?;
        let Some(child_mod) = find_child_module_type(mod_sv, inst_cand) else {
            break;
        };
        if find_mod_sv(translation, &child_mod).is_some() {
            curr_mod = child_mod;
            rem = rest;
            depth += 1;
        } else {
            break;
        }
    }

    // Check explicit slice suffix on the leaf signal (e.g. `wide[7:0]`, `bus[0 +: 4]`, `arr[1]`)
    let mut index_brackets = Vec::new();
    let base_rem = if let Some(first_bracket) = rem.find('[') {
        let mut s = &rem[first_bracket..];
        while let Some(open) = s.find('[') {
            let close = s[open + 1..].find(']')? + open + 1;
            index_brackets.push(&s[open + 1..close]);
            s = &s[close + 1..];
        }
        &rem[..first_bracket]
    } else {
        rem
    };

    if let Some(&last_sel) = index_brackets.last() {
        if let Some((_, len_s)) = last_sel
            .split_once("+:")
            .or_else(|| last_sel.split_once("-:"))
        {
            if let Some(w) = eval_sv_const_expr(len_s)
                && w > 0
            {
                return Some(w as u32);
            }
        } else if let Some((msb_s, lsb_s)) = last_sel.split_once(':')
            && let (Some(msb), Some(lsb)) = (eval_sv_const_expr(msb_s), eval_sv_const_expr(lsb_s))
        {
            return Some((msb - lsb).unsigned_abs() as u32 + 1);
        }
    }

    let mod_sv = find_mod_sv(translation, &curr_mod)?;
    let sv_ident = resolve_sv_signal_in_module_with_sv(
        &translation.name_map,
        &curr_mod,
        Some(mod_sv),
        base_rem,
    );
    let dims = lookup_sv_decl_packed_dims(mod_sv, &sv_ident)?;
    if index_brackets.len() >= dims.len() {
        return Some(1);
    }
    let width: u32 = dims[index_brackets.len()..].iter().copied().product();
    Some(width.max(1))
}

fn merge_debugger_components_into_translation(
    translation: &mut Translation,
    board: Board,
    components: &[&str],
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
    let comp_tr = comp_ws.translate_with(&lucid_sv::TranslateOptions { simulation: false });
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
        let inferred = sig
            .width
            .or_else(|| infer_signal_width_from_translation(translation, top_module, &sig.path));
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

    let required = required_debugger_components(inst_profile, inst_transport);
    merge_debugger_components_into_translation(translation, board, &required, library)?;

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
            name_map: NameMap::default(),
            diagnostics: Vec::new(),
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
            src_dir.join("alchitry_top.luc"),
            "module alchitry_top (\n    input clk,\n    input rst_n,\n    output led[8]\n) {\n    .clk(clk) {\n        dff ctr[8](#INIT(0))\n    }\n    always {\n        ctr.d = ctr.q + 1\n        led = ctr.q\n    }\n}\n",
        )
        .unwrap();

        let alp_path = proj_dir.join("demo.alp");
        let alp_text = serde_json::json!({
            "project": {
                "type": "V1.3",
                "projectName": "Demo",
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
            ..DebugConfig::default()
        };
        cfg.domains.push(DebugProbeDomain {
            clock: "clk".to_owned(),
            reset: None,
            clock_freq_hz: Some(100_000_000),
            signals: vec![DebugProbeSignal {
                path: "ctr".to_owned(),
                width: None,
                radix: Some("unsigned".to_owned()),
            }],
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
