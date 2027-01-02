use std::collections::{BTreeMap, HashMap, HashSet};

use lucid_sv::{InstanceName, ModuleName, NameMap, SignalName, SignalShape};

use crate::timing_model::{
    ModuleTimingHotspot, ResolvedEndpointConfidence, ResolvedLucidLocation, TimingCheckType,
    TimingPath, TimingSummary,
};

pub struct NameMapResolver<'a> {
    modules_by_sv: HashMap<&'a str, &'a ModuleName>,
    modules_by_lucid: HashMap<&'a str, &'a ModuleName>,
    top_sv_module: Option<&'a str>,
}

impl<'a> NameMapResolver<'a> {
    pub fn new(name_map: &'a NameMap, top_sv_module: Option<&'a str>) -> Self {
        let mut modules_by_sv = HashMap::new();
        let mut modules_by_lucid = HashMap::new();
        for module in name_map.all_modules() {
            modules_by_sv
                .entry(module.sv_module.as_str())
                .or_insert(module);
            modules_by_lucid
                .entry(module.lucid_module.as_str())
                .or_insert(module);
        }
        let top_sv_module = top_sv_module.or_else(|| infer_top_sv_module(name_map));
        Self {
            modules_by_sv,
            modules_by_lucid,
            top_sv_module,
        }
    }

    fn lookup_module(&self, name: &str) -> Option<&'a ModuleName> {
        self.modules_by_sv
            .get(name)
            .or_else(|| self.modules_by_lucid.get(name))
            .copied()
    }

    pub fn resolve(&self, raw: &str) -> Option<ResolvedLucidLocation> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let top_module = self.top_sv_module.and_then(|top| self.lookup_module(top))?;

        let segments = tokenize_netlist_path(trimmed);
        if segments.is_empty() {
            return None;
        }

        let mut current_module = top_module;
        let mut instance_path: Vec<String> = Vec::new();
        let mut pending_indices: Vec<String> = Vec::new();
        let mut idx = 0usize;
        let mut last_inst: Option<(&InstanceName, &ModuleName)> = None;

        // Skip leading top module name if the tool included it (e.g. `alchitry_top/u_alu/...`).
        if segments.len() > 1 {
            let first_base = strip_brackets(&segments[0]).0;
            if first_base == current_module.sv_module || first_base == current_module.lucid_module {
                idx = 1;
            }
        }

        while idx < segments.len() {
            let seg = &segments[idx];
            if let Some((for_inst, bracket)) = parse_forloop_segment(seg) {
                if let Some(bracket) = bracket {
                    pending_indices.push(bracket);
                }
                // Accumulate nested generate-loop dimensions (`forLoop_idx_0_m[1]/forLoop_idx_1_m[3]`)
                // and defer to the following instance segment (including SV-escaped names like `L_reg`).
                if idx + 1 < segments.len() {
                    let next_seg = &segments[idx + 1];
                    if parse_forloop_segment(next_seg)
                        .is_some_and(|(next_for, _)| next_for == for_inst)
                    {
                        idx += 1;
                        continue;
                    }
                    let next_base = strip_brackets(next_seg).0;
                    let next_matches_inst = next_base == for_inst
                        || find_instance(current_module, for_inst).is_some_and(|inst| {
                            inst.sv_name == next_base || inst.lucid_name == next_base
                        });
                    if next_matches_inst {
                        idx += 1;
                        continue;
                    }
                }
                if let Some(inst) = find_instance(current_module, for_inst) {
                    let display_inst =
                        format_instance_with_indices(&inst.lucid_name, &pending_indices);
                    pending_indices.clear();
                    instance_path.push(display_inst);
                    last_inst = Some((inst, current_module));
                    if let Some(child) = self.lookup_module(inst.sv_module.as_str()) {
                        current_module = child;
                        idx += 1;
                        continue;
                    } else {
                        return Some(build_ip_core_location(&instance_path, inst, current_module));
                    }
                }
                idx += 1;
                continue;
            }

            if let Some((inst, consumed, matched_display)) =
                match_instance_at(current_module, &segments, idx)
            {
                let is_leaf_instance = idx + consumed == segments.len();
                let transparent = is_transparent_dispatch_wrapper(current_module, inst);
                if !is_leaf_instance {
                    if !transparent {
                        let display_inst =
                            format_instance_with_indices(&matched_display, &pending_indices);
                        pending_indices.clear();
                        instance_path.push(display_inst);
                        last_inst = Some((inst, current_module));
                    } else {
                        pending_indices.clear();
                    }
                    if let Some(child) = self.lookup_module(inst.sv_module.as_str()) {
                        current_module = child;
                        idx += consumed;
                        continue;
                    } else {
                        return Some(build_ip_core_location(&instance_path, inst, current_module));
                    }
                }
            }

            // Try matching a signal inside `current_module` (even if there is a trailing pin segment).
            if let Some((signal, bit_index)) = match_signal_in_module(current_module, seg)
                .or_else(|| match_hls_reg_in_module(current_module, &segments[idx..]))
            {
                let display =
                    format_lucid_display(&instance_path, &signal.lucid_name, bit_index.as_deref());
                return Some(ResolvedLucidLocation {
                    display,
                    module: Some(current_module.lucid_module.clone()),
                    instance_path,
                    signal: Some(signal.lucid_name.clone()),
                    bit_index,
                    file: Some(current_module.lucid_file.clone()),
                    start: Some(signal.start),
                    end: Some(signal.end),
                    confidence: ResolvedEndpointConfidence::Exact,
                });
            }

            // Handle Synplify/nextpnr flattened `inst_signal` or trailing pin tokens when we're at the leaf.
            if let Some((inst, consumed, matched_display)) =
                match_instance_at(current_module, &segments, idx)
                && idx + consumed == segments.len()
            {
                if !is_transparent_dispatch_wrapper(current_module, inst) {
                    let display_inst =
                        format_instance_with_indices(&matched_display, &pending_indices);
                    instance_path.push(display_inst);
                }
                let is_known_module = self.lookup_module(inst.sv_module.as_str()).is_some();
                return Some(ResolvedLucidLocation {
                    display: instance_path.join("."),
                    module: Some(inst.lucid_module.clone()),
                    instance_path,
                    signal: None,
                    bit_index: None,
                    file: Some(current_module.lucid_file.clone()),
                    start: Some(inst.start),
                    end: Some(inst.end),
                    confidence: if is_known_module {
                        ResolvedEndpointConfidence::ModuleOnly
                    } else {
                        ResolvedEndpointConfidence::IpCore
                    },
                });
            }

            idx += 1;
        }

        // Before falling back to ModuleOnly, try fuzzy matching Yosys `$abc$...` leaf segments
        // inside `current_module`. Do NOT fuzzy-match arbitrary Vivado synthesized cells/nets
        // (such as `D_dmin_q_reg[31]_i_3` or `D_dmin_q_reg[31]_3[1]`), which are combinational
        // logic or internal buses rather than the Lucid register itself.
        let fuzzy_target = if instance_path.is_empty() {
            trimmed
        } else {
            segments.last().map(String::as_str).unwrap_or(trimmed)
        };
        if fuzzy_target.starts_with('$')
            && let Some((signal, bit_index)) = fuzzy_match_signal(current_module, fuzzy_target)
        {
            let display =
                format_lucid_display(&instance_path, &signal.lucid_name, bit_index.as_deref());
            return Some(ResolvedLucidLocation {
                display,
                module: Some(current_module.lucid_module.clone()),
                instance_path,
                signal: Some(signal.lucid_name.clone()),
                bit_index,
                file: Some(current_module.lucid_file.clone()),
                start: Some(signal.start),
                end: Some(signal.end),
                confidence: ResolvedEndpointConfidence::Exact,
            });
        }

        // We walked into at least one user submodule instance (Lucid or SV), even if the leaf cell was a synthesized LUT/carry.
        if !instance_path.is_empty() {
            let (file, start, end) = if !current_module.lucid_file.is_empty() {
                (Some(current_module.lucid_file.clone()), None, None)
            } else if let Some((inst, parent)) = last_inst {
                (
                    Some(parent.lucid_file.clone()),
                    Some(inst.start),
                    Some(inst.end),
                )
            } else {
                (None, None, None)
            };
            return Some(ResolvedLucidLocation {
                display: instance_path.join("."),
                module: Some(current_module.lucid_module.clone()),
                instance_path,
                signal: None,
                bit_index: None,
                file,
                start,
                end,
                confidence: ResolvedEndpointConfidence::ModuleOnly,
            });
        }

        None
    }
}

fn infer_top_sv_module(name_map: &NameMap) -> Option<&str> {
    let mut instantiated = HashSet::new();
    for module in name_map.all_modules() {
        for inst in &module.instances {
            instantiated.insert(inst.sv_module.as_str());
            instantiated.insert(inst.lucid_module.as_str());
        }
    }
    let roots: Vec<&ModuleName> = name_map
        .all_modules()
        .filter(|m| {
            !instantiated.contains(m.sv_module.as_str())
                && !instantiated.contains(m.lucid_module.as_str())
        })
        .collect();
    roots
        .iter()
        .copied()
        .find(|m| matches!(m.lucid_module.as_str(), "alchitry_top" | "top"))
        .or_else(|| roots.first().copied())
        .or_else(|| name_map.all_modules().next())
        .map(|m| m.sv_module.as_str())
}

pub fn apply_name_map_to_timing(
    summary: &mut TimingSummary,
    name_map: &NameMap,
    top_sv_module: Option<&str>,
) {
    let resolver = NameMapResolver::new(name_map, top_sv_module);
    for path in &mut summary.paths {
        if path.source_lucid.is_none() {
            path.source_lucid = resolver.resolve(&path.source);
        }
        if path.destination_lucid.is_none() {
            path.destination_lucid = resolver.resolve(&path.destination);
        }
        for hop in &mut path.hops {
            if hop.lucid.is_none() {
                hop.lucid = resolver.resolve(&hop.resource);
            }
        }
    }
    if let Some(worst) = summary.worst_path.as_mut() {
        if let Some(first) = summary.paths.first() {
            if worst.lucid_source.is_none()
                && worst.source.as_deref() == Some(first.source.as_str())
            {
                worst.lucid_source = first
                    .source_lucid
                    .as_ref()
                    .filter(|loc| loc.has_meaningful_name())
                    .map(ResolvedLucidLocation::to_mapped_endpoint);
            }
            if worst.lucid_destination.is_none()
                && worst.destination.as_deref() == Some(first.destination.as_str())
            {
                worst.lucid_destination = first
                    .destination_lucid
                    .as_ref()
                    .filter(|loc| loc.has_meaningful_name())
                    .map(ResolvedLucidLocation::to_mapped_endpoint);
            }
        }
        if worst.lucid_source.is_none()
            && let Some(src) = worst.source.as_deref()
        {
            worst.lucid_source = resolver
                .resolve(src)
                .filter(ResolvedLucidLocation::has_meaningful_name)
                .map(|loc| loc.to_mapped_endpoint());
        }
        if worst.lucid_destination.is_none()
            && let Some(dst) = worst.destination.as_deref()
        {
            worst.lucid_destination = resolver
                .resolve(dst)
                .filter(ResolvedLucidLocation::has_meaningful_name)
                .map(|loc| loc.to_mapped_endpoint());
        }
    }
    summary.module_hotspots = compute_module_hotspots(summary);
}

/// Returns the hotspot key (`instance_path`) that [`compute_module_hotspots`] assigns to `path`.
pub fn path_hotspot_key(path: &TimingPath) -> String {
    path_hotspot_scope(path).0
}

fn path_hotspot_scope(path: &TimingPath) -> (String, String, Option<String>) {
    let loc = path
        .destination_lucid
        .as_ref()
        .or(path.source_lucid.as_ref());
    if let Some(loc) = loc {
        let inst = if loc.instance_path.is_empty() {
            loc.module.clone().unwrap_or_else(|| "(top)".to_owned())
        } else {
            loc.instance_path.join(".")
        };
        let module = loc.module.clone().unwrap_or_else(|| inst.clone());
        (inst, module, loc.file.clone())
    } else {
        let inferred = infer_raw_scope(&path.destination)
            .or_else(|| infer_raw_scope(&path.source))
            .unwrap_or_else(|| "(top)".to_owned());
        (inferred.clone(), inferred, None)
    }
}

fn include_path_in_hotspots(path: &TimingPath) -> bool {
    match path.check_type {
        TimingCheckType::Setup => true,
        TimingCheckType::Hold
        | TimingCheckType::Removal
        | TimingCheckType::PulseWidth
        | TimingCheckType::Recovery => path.is_failing(),
    }
}

pub fn compute_module_hotspots(summary: &TimingSummary) -> Vec<ModuleTimingHotspot> {
    let mut by_key: BTreeMap<String, ModuleTimingHotspot> = BTreeMap::new();
    for path in &summary.paths {
        if !include_path_in_hotspots(path) {
            continue;
        }
        let (instance_path, module_name, file) = path_hotspot_scope(path);

        let entry = by_key
            .entry(instance_path.clone())
            .or_insert_with(|| ModuleTimingHotspot {
                instance_path,
                module_name,
                file,
                failing_paths: 0,
                total_paths: 0,
                worst_slack_ns: None,
            });
        entry.total_paths = entry.total_paths.saturating_add(1);
        if path.is_failing() {
            entry.failing_paths = entry.failing_paths.saturating_add(1);
        }
        if let Some(slack) = path.slack_ns {
            entry.worst_slack_ns = Some(match entry.worst_slack_ns {
                Some(current) => current.min(slack),
                None => slack,
            });
        }
    }

    let mut hotspots: Vec<ModuleTimingHotspot> = by_key.into_values().collect();
    hotspots.sort_by(|a, b| {
        b.failing_paths
            .cmp(&a.failing_paths)
            .then_with(|| {
                a.worst_slack_ns
                    .unwrap_or(f64::INFINITY)
                    .total_cmp(&b.worst_slack_ns.unwrap_or(f64::INFINITY))
            })
            .then_with(|| a.instance_path.cmp(&b.instance_path))
    });
    hotspots
}

fn infer_raw_scope(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() >= 3 {
        Some(parts[..parts.len() - 2].join("."))
    } else if parts.len() == 2 && !is_pin_suffix(parts[1]) {
        Some(parts[0].to_owned())
    } else {
        None
    }
}

fn build_ip_core_location(
    instance_path: &[String],
    inst: &InstanceName,
    parent: &ModuleName,
) -> ResolvedLucidLocation {
    ResolvedLucidLocation {
        display: format!("{} ({})", instance_path.join("."), inst.lucid_module),
        module: Some(inst.lucid_module.clone()),
        instance_path: instance_path.to_vec(),
        signal: None,
        bit_index: None,
        file: Some(parent.lucid_file.clone()),
        start: Some(inst.start),
        end: Some(inst.end),
        confidence: ResolvedEndpointConfidence::IpCore,
    }
}

fn find_instance<'a>(module: &'a ModuleName, name: &str) -> Option<&'a InstanceName> {
    module
        .instances
        .iter()
        .find(|inst| inst.sv_name == name || inst.lucid_name == name)
}

fn is_transparent_dispatch_wrapper(module: &ModuleName, inst: &InstanceName) -> bool {
    module.signals.is_empty()
        && inst.sv_name.starts_with(sv_adapter::LUCID_MONO_GEN_PREFIX)
        && inst
            .sv_name
            .strip_suffix(sv_adapter::LUCID_MONO_INSTANCE_NAME)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// Matches an instance in `module` starting at `segments[idx]`, supporting both plain
/// instances (`u_alu`) and multi-segment generate-block-prefixed instances
/// (`gen_lane[2]/u_work` matching `sv_name = "gen_lane.u_work"`).
///
/// Returns `(instance, segments_consumed, display_name_with_brackets)`.
fn match_instance_at<'a>(
    module: &'a ModuleName,
    segments: &[String],
    idx: usize,
) -> Option<(&'a InstanceName, usize, String)> {
    let mut best: Option<(&'a InstanceName, usize, String)> = None;
    for inst in &module.instances {
        let sv_parts: Vec<&str> = inst.sv_name.split('.').collect();
        if sv_parts.len() > 1 {
            if idx + sv_parts.len() <= segments.len() {
                let mut formatted = Vec::with_capacity(sv_parts.len());
                let mut matched = true;
                for (offset, expected) in sv_parts.iter().enumerate() {
                    let (base, bracket) = strip_brackets(&segments[idx + offset]);
                    if base != *expected {
                        matched = false;
                        break;
                    }
                    if let Some(bracket) = bracket {
                        formatted.push(format!("{base}{bracket}"));
                    } else {
                        formatted.push(base.to_owned());
                    }
                }
                if matched
                    && best
                        .as_ref()
                        .is_none_or(|(_, best_len, _)| sv_parts.len() > *best_len)
                {
                    best = Some((inst, sv_parts.len(), formatted.join(".")));
                }
            }
            continue;
        }
        let (base, bracket) = strip_brackets(&segments[idx]);
        if base == inst.sv_name || base == inst.lucid_name {
            let display = match bracket {
                Some(b) => format!("{}{b}", inst.lucid_name),
                None => inst.lucid_name.clone(),
            };
            if best.as_ref().is_none_or(|(_, best_len, _)| 1 > *best_len) {
                best = Some((inst, 1, display));
            }
        }
    }
    best
}

fn format_instance_with_indices(name: &str, indices: &[String]) -> String {
    if indices.is_empty() {
        name.to_owned()
    } else if let Some(first_bracket) = name.find('[') {
        format!(
            "{}{}{}",
            &name[..first_bracket],
            indices.join(""),
            &name[first_bracket..]
        )
    } else {
        format!("{name}{}", indices.join(""))
    }
}

fn format_lucid_display(instance_path: &[String], signal: &str, bit_index: Option<&str>) -> String {
    let mut out = String::new();
    if !instance_path.is_empty() {
        out.push_str(&instance_path.join("."));
        out.push('.');
    }
    out.push_str(signal);
    if let Some(bit) = bit_index {
        out.push_str(bit);
    }
    out
}

fn parse_forloop_segment(seg: &str) -> Option<(&str, Option<String>)> {
    // Matches `forLoop_idx_0_foo[2]` -> `("foo", Some("[2]"))`
    let rest = seg.strip_prefix("forLoop_idx_")?;
    let (_, after_idx) = rest.split_once('_')?;
    let (name, bracket) = strip_brackets(after_idx);
    if name.is_empty() {
        return None;
    }
    Some((name, bracket.map(str::to_owned)))
}

fn tokenize_netlist_path(raw: &str) -> Vec<String> {
    // Remove leading/trailing whitespace and any parenthesized Vivado annotations.
    let mut s = raw.trim();
    if let Some((before, _)) = s.split_once(" (") {
        s = before.trim();
    }
    let mut segments = Vec::new();
    for slash_part in s.split('/') {
        let part = slash_part.trim().trim_start_matches('\\');
        if part.is_empty() || (!segments.is_empty() && is_pin_suffix(part)) {
            continue;
        }
        if part.starts_with('$') {
            segments.push(part.to_owned());
            continue;
        }
        // Split dot-separated hierarchy (nextpnr / Synplify / Vivado generate blocks),
        // dropping trailing primitive pin tokens like `.Q`, `.D`, `.C`, `.I0`, `.O`
        // only when preceded by at least one cell/hierarchy token.
        let mut dot_parts: Vec<&str> = part.split('.').collect();
        while dot_parts.last().is_some_and(|last| {
            last.is_empty()
                || ((dot_parts.len() > 1 || !segments.is_empty()) && is_pin_suffix(last))
        }) {
            dot_parts.pop();
        }
        for dp in dot_parts {
            let cleaned = dp.trim().trim_start_matches('\\');
            if !cleaned.is_empty() {
                segments.push(cleaned.to_owned());
            }
        }
    }
    segments
}

fn is_pin_suffix(token: &str) -> bool {
    let (base, brackets, tail) = split_leaf_token(token);
    if !tail.is_empty() {
        return false;
    }
    if let Some(raw_brackets) = brackets {
        // Indexed uppercase FPGA primitive pins (e.g. CARRY4 `CO[0..3]`, `O[0..3]`, `S[0..3]`,
        // `DI[0..3]`, DSP `A[..]`, `B[..]`, `C[..]`, `D[..]`, `P[..]`, BRAM `DOADO[..]`, etc.).
        if parse_bracket_tokens(raw_brackets)
            .is_none_or(|tokens| tokens.iter().any(|t| t.parse::<u32>().is_err()))
        {
            return false;
        }
        return matches!(
            base,
            "O" | "CO"
                | "S"
                | "DI"
                | "DO"
                | "A"
                | "B"
                | "C"
                | "D"
                | "P"
                | "Q"
                | "WE"
                | "WEBWE"
                | "WEA"
                | "WEB"
                | "DOADO"
                | "DOBDO"
                | "DOPADOP"
                | "DOPBDOP"
                | "DIADI"
                | "DIBDI"
                | "ADDRARDADDR"
                | "ADDRBWRADDR"
                | "OPMODE"
                | "ALUMODE"
                | "INMODE"
        );
    }
    matches!(
        base,
        "C" | "D"
            | "Q"
            | "O"
            | "I"
            | "I0"
            | "I1"
            | "I2"
            | "I3"
            | "I4"
            | "I5"
            | "CE"
            | "R"
            | "S"
            | "CLR"
            | "PRE"
            | "CLK"
            | "CLKIN"
            | "CLKOUT"
            | "CO"
            | "CI"
            | "CYINIT"
            | "DI"
            | "DO"
            | "DOA"
            | "DOB"
            | "A"
            | "B"
            | "P"
            | "E"
            | "SR"
            | "LO"
    )
}

/// Splits a netlist token into `(base, contiguous_brackets, trailing_suffix)`.
///
/// Only contiguous `[...]` groups starting at the first `[` are returned as `brackets`,
/// leaving any trailing synthesized suffix (such as `_repN`, `_i_3`, or `_3[1]`) in `tail`.
fn split_leaf_token(token: &str) -> (&str, Option<&str>, &str) {
    let Some(first_open) = token.find('[') else {
        return (token, None, "");
    };
    let base = &token[..first_open];
    let mut cursor = first_open;
    while token[cursor..].starts_with('[') {
        let Some(rel_close) = token[cursor..].find(']') else {
            return (base, None, &token[first_open..]);
        };
        cursor += rel_close + 1;
    }
    let brackets = (cursor > first_open).then_some(&token[first_open..cursor]);
    let tail = &token[cursor..];
    (base, brackets, tail)
}

fn strip_brackets(token: &str) -> (&str, Option<&str>) {
    let (base, brackets, tail) = split_leaf_token(token);
    if tail.is_empty() {
        (base, brackets)
    } else {
        (token, None)
    }
}

fn parse_bracket_tokens(raw_bracket: &str) -> Option<Vec<&str>> {
    let mut tokens = Vec::new();
    let mut rest = raw_bracket;
    while !rest.is_empty() {
        let after_open = rest.strip_prefix('[')?;
        let close = after_open.find(']')?;
        let inner = after_open[..close].trim();
        if inner.is_empty() {
            return None;
        }
        tokens.push(inner);
        rest = &after_open[close + 1..];
    }
    (!tokens.is_empty()).then_some(tokens)
}

/// Decodes a single flat bit index (0 = LSB) within a packed Lucid `SignalShape`.
/// Matches SystemVerilog `typedef struct packed` / `lucid_sv` packing where the last
/// struct field starts at bit 0 and the first struct field occupies the highest bits.
fn resolve_flat_bit(shape: &SignalShape, bit: u32) -> Option<String> {
    match shape {
        SignalShape::Bits { width } => {
            if bit >= *width {
                return None;
            }
            if *width <= 1 {
                Some(String::new())
            } else {
                Some(format!("[{bit}]"))
            }
        }
        SignalShape::Array { len, elem } => {
            let elem_bits = elem.bit_width()?;
            if elem_bits == 0 {
                return None;
            }
            let idx = bit / elem_bits;
            let rem = bit % elem_bits;
            if idx >= *len {
                return None;
            }
            let tail = resolve_flat_bit(elem, rem)?;
            Some(format!("[{idx}]{tail}"))
        }
        SignalShape::Struct { fields } => {
            let mut offset = 0u32;
            for field in fields.iter().rev() {
                let fw = field.shape.bit_width()?;
                if bit >= offset && bit < offset.checked_add(fw)? {
                    let tail = resolve_flat_bit(&field.shape, bit - offset)?;
                    return Some(format!(".{}{tail}", field.name));
                }
                offset = offset.checked_add(fw)?;
            }
            None
        }
    }
}

/// Maps one or more netlist bracket tokens (e.g. `["31", "0"]`, `["42"]`, `["d", "y", "0"]`)
/// back onto Lucid array indices and struct member accesses using `SignalShape`.
fn resolve_brackets_with_shape(shape: &SignalShape, tokens: &[&str]) -> Option<String> {
    if tokens.is_empty() {
        return Some(String::new());
    }
    let head = tokens[0];
    let rest = &tokens[1..];

    // Named struct member bracket (e.g. Vivado `D_dmin_q_reg[d][y][0]`).
    let Ok(index) = head.parse::<u32>() else {
        if let SignalShape::Struct { fields } = shape
            && let Some(field) = fields.iter().find(|f| f.name == head)
        {
            let tail = resolve_brackets_with_shape(&field.shape, rest)?;
            return Some(format!(".{}{tail}", field.name));
        }
        return None;
    };

    match shape {
        SignalShape::Bits { width } => {
            if !rest.is_empty() || index >= *width {
                return None;
            }
            if *width <= 1 {
                Some(String::new())
            } else {
                Some(format!("[{index}]"))
            }
        }
        SignalShape::Array { len, elem } => {
            if !rest.is_empty() {
                if index >= *len {
                    return None;
                }
                let tail = resolve_brackets_with_shape(elem, rest)?;
                Some(format!("[{index}]{tail}"))
            } else {
                // Single numeric bracket on a flattened array/struct-array register:
                // decode as a flat bit index across the full packed shape.
                resolve_flat_bit(shape, index)
            }
        }
        SignalShape::Struct { .. } => {
            if rest.is_empty() {
                resolve_flat_bit(shape, index)
            } else {
                None
            }
        }
    }
}

/// Resolves netlist brackets against `signal`.
///
/// Returns:
/// - `Some(None)` when the signal has no brackets (or resolves to a 1-bit scalar with no suffix)
/// - `Some(Some(suffix))` when brackets map cleanly to a Lucid suffix (e.g. `.x[15]` or `[7]`)
/// - `None` when brackets are malformed or incompatible with `signal.shape` (rejecting the match)
fn resolve_signal_suffix(signal: &SignalName, raw_bracket: Option<&str>) -> Option<Option<String>> {
    let Some(raw) = raw_bracket else {
        return Some(None);
    };
    let tokens = parse_bracket_tokens(raw)?;
    if let Some(shape) = &signal.shape {
        let resolved = resolve_brackets_with_shape(shape, &tokens)?;
        return Some((!resolved.is_empty()).then_some(resolved));
    }
    // Without a structured shape, only accept plain non-negative integer indices (e.g. `[7]`).
    if tokens.iter().all(|tok| tok.parse::<u32>().is_ok()) {
        Some(Some(raw.to_owned()))
    } else {
        None
    }
}

/// Returns true only when a trailing suffix after signal brackets (e.g. `_repN`, `_replica_1`,
/// `__0`, `_srl2`) still refers to the same flip-flop/signal rather than a synthesized
/// combinational cell (`_i_3`), internal wire (`_n_0`), or synthetic sub-bus (`_3[1]`).
fn is_allowed_post_bracket_suffix(tail: &str) -> bool {
    if tail.is_empty() {
        return true;
    }
    let mut current = tail.to_owned();
    for _ in 0..6 {
        if current.is_empty() {
            return true;
        }
        let next = strip_one_register_or_buf_suffix(&current);
        if next == current {
            return false;
        }
        current = next;
    }
    current.is_empty()
}

fn match_signal_in_module<'a>(
    module: &'a ModuleName,
    segment: &str,
) -> Option<(&'a SignalName, Option<String>)> {
    if segment.starts_with('$') {
        return fuzzy_match_signal(module, segment);
    }
    // Strip any `$...` Yosys suffix first (e.g. `D_cnt_q[0]$_DFF_P_` -> `D_cnt_q[0]`).
    let before_dollar = segment.split('$').next().unwrap_or(segment);
    let (raw_base, raw_bracket, tail) = split_leaf_token(before_dollar);
    if !is_allowed_post_bracket_suffix(tail) {
        return None;
    }

    for candidate in demangle_leaf_candidates(raw_base) {
        if let Some(signal) = module
            .signals
            .iter()
            .find(|s| s.sv_name == candidate || s.lucid_name == candidate)
            && let Some(suffix) = resolve_signal_suffix(signal, raw_bracket)
        {
            return Some((signal, suffix));
        }
        // Streaming `hls pipeline` stage and skid-buffer registers (`_main_<sig>`,
        // `_skid_<sig>`, `_s<N>_<sig>`) are only valid inside the currently resolved module.
        if let Some(hls_name) = strip_hls_pipeline_reg_prefix(&candidate)
            && let Some(signal) = module
                .signals
                .iter()
                .find(|s| s.sv_name == hls_name || s.lucid_name == hls_name)
            && let Some(suffix) = resolve_signal_suffix(signal, raw_bracket)
        {
            return Some((signal, suffix));
        }
    }
    None
}

fn strip_hls_pipeline_reg_prefix(candidate: &str) -> Option<&str> {
    if let Some(rest) = candidate
        .strip_prefix("_main_")
        .or_else(|| candidate.strip_prefix("_skid_"))
    {
        return (!rest.is_empty()).then_some(rest);
    }
    if let Some(rest) = candidate.strip_prefix("_s")
        && let Some((digits, tail)) = rest.split_once('_')
        && !digits.is_empty()
        && !tail.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(tail);
    }
    None
}

/// Matches Calyx HLS register sub-hierarchies inside `module` (e.g. `V_acc/out_reg[15]` or
/// `V_acc.out_SB_DFF_Q[15]`), rejecting combinational LUT cells like `V_acc/out_reg[15]_i_1`.
fn match_hls_reg_in_module<'a>(
    module: &'a ModuleName,
    remaining: &[String],
) -> Option<(&'a SignalName, Option<String>)> {
    let (cell_seg, raw_bracket) = match remaining {
        [cell] => {
            let before_dollar = cell.split('$').next().unwrap_or(cell);
            let (base, bracket, tail) = split_leaf_token(before_dollar);
            if !is_allowed_post_bracket_suffix(tail) {
                return None;
            }
            (base, bracket)
        }
        [cell, leaf] => {
            let bracket = parse_hls_reg_out_leaf(leaf)?;
            (cell.as_str(), bracket)
        }
        _ => return None,
    };

    let signal = module.signals.iter().find(|s| {
        s.sv_name
            .strip_prefix("_c_")
            .and_then(|inner| inner.strip_suffix("_out"))
            .is_some_and(|inner| inner == cell_seg)
            || (s.kind == "Var"
                && cell_seg
                    .strip_prefix("V_")
                    .or_else(|| cell_seg.strip_prefix("_c_V_"))
                    .is_some_and(|var_name| var_name == s.lucid_name))
    })?;
    let suffix = resolve_signal_suffix(signal, raw_bracket)?;
    Some((signal, suffix))
}

/// Parses the leaf register cell inside a Calyx `std_reg` instance (such as `out_reg[15]`,
/// `out_SB_DFF_Q[15]`, or `out`), returning `Some(bracket)` only for genuine register leaves.
fn parse_hls_reg_out_leaf(leaf: &str) -> Option<Option<&str>> {
    let before_dollar = leaf.split('$').next().unwrap_or(leaf);
    let (raw_base, raw_bracket, tail) = split_leaf_token(before_dollar);
    if !is_allowed_post_bracket_suffix(tail) {
        return None;
    }
    let is_out = demangle_leaf_candidates(raw_base)
        .iter()
        .any(|cand| cand == "out")
        || ["_SB_DFF", "_DFF", "_FDRE", "_FDSE", "_FDCE", "_FDPE"]
            .iter()
            .any(|marker| {
                raw_base
                    .split_once(marker)
                    .is_some_and(|(head, _)| head == "out")
            });
    is_out.then_some(raw_bracket)
}

fn fuzzy_match_signal<'a>(
    module: &'a ModuleName,
    raw: &str,
) -> Option<(&'a SignalName, Option<String>)> {
    // Prefer longest sv_name match so `D_count_q` beats `count`.
    let mut best: Option<(&SignalName, Option<String>)> = None;
    for signal in &module.signals {
        if signal.sv_name.len() < 3 {
            continue;
        }
        if let Some(pos) = raw.find(&signal.sv_name) {
            let after = &raw[pos + signal.sv_name.len()..];
            let boundary_before = pos == 0
                || !raw.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    && raw.as_bytes()[pos - 1] != b'_';
            let boundary_after = after.is_empty()
                || after.starts_with('[')
                || after.starts_with('_')
                || after.starts_with('$')
                || after.starts_with('/')
                || after.starts_with('.');
            if boundary_before && boundary_after {
                let before_dollar = after.split('$').next().unwrap_or(after);
                let (mid, raw_bracket, tail) = split_leaf_token(before_dollar);
                if !is_allowed_post_bracket_suffix(mid) || !is_allowed_post_bracket_suffix(tail) {
                    continue;
                }
                let Some(suffix) = resolve_signal_suffix(signal, raw_bracket) else {
                    continue;
                };
                if best
                    .as_ref()
                    .is_none_or(|(prev, _)| signal.sv_name.len() > prev.sv_name.len())
                {
                    best = Some((signal, suffix));
                }
            }
        }
    }
    best
}

fn demangle_leaf_candidates(raw_base: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let mut push = |s: &str| {
        if !s.is_empty() && !candidates.iter().any(|existing| existing == s) {
            candidates.push(s.to_owned());
        }
    };

    push(raw_base);

    // Strip Vivado / Synplify / Yosys register/buffer suffixes iteratively.
    let mut current = raw_base.to_owned();
    for _ in 0..6 {
        let next = strip_one_tool_suffix(&current);
        if next == current {
            break;
        }
        push(&next);
        current = next;
    }

    // Handle Synplify `un1_<name>` prefix.
    if let Some(rest) = current.strip_prefix("un")
        && let Some((digits, tail)) = rest.split_once('_')
        && !digits.is_empty()
        && digits.chars().all(|c| c.is_ascii_digit())
    {
        push(tail);
    }

    // If a register is named `foo_q` or `D_foo_q` vs `foo_d`, try direct Lucid forms.
    if let Some(inner) = current
        .strip_prefix("D_")
        .and_then(|s| s.strip_suffix("_q"))
    {
        push(&format!("{inner}.q"));
    }
    if let Some(inner) = current
        .strip_prefix("D_")
        .and_then(|s| s.strip_suffix("_d"))
    {
        push(&format!("{inner}.d"));
    }

    candidates
}

/// Strips a single register-replication, SRL, or IO/clock buffer suffix.
/// Deliberately does NOT strip Vivado combinational cell suffixes (`_i_<N>`) or
/// synthesized internal net suffixes (`_n_<N>`, `_<N>[<M>]`).
fn strip_one_register_or_buf_suffix(s: &str) -> String {
    // Strip trailing `__<digits>` (Vivado duplicate register suffix, e.g. `foo_reg__0`)
    if let Some(idx) = s.rfind("__")
        && !s[idx + 2..].is_empty()
        && s[idx + 2..].chars().all(|c| c.is_ascii_digit())
    {
        return s[..idx].to_owned();
    }
    // Strip trailing `_srl<digits>` (Vivado shift-register LUT implementing a FF stage)
    if let Some(idx) = s.rfind("_srl")
        && !s[idx + 4..].is_empty()
        && s[idx + 4..].chars().all(|c| c.is_ascii_digit())
    {
        return s[..idx].to_owned();
    }
    // Strip trailing `_rep<digits>`, `_repN`, `_repN_<digits>`, or `_replica<digits>` (Vivado fanout replication)
    for marker in ["_replica", "_repN", "_rep"] {
        if let Some(idx) = s.rfind(marker) {
            let tail = &s[idx + marker.len()..];
            if tail.is_empty() || tail.chars().all(|c| c.is_ascii_digit() || c == '_') {
                return s[..idx].to_owned();
            }
        }
    }
    for suffix in [
        "_inferred",
        "_reg",
        "_IBUF_BUFG_inst",
        "_IBUF_inst",
        "_OBUF_inst",
        "_BUFG_inst",
        "_IBUF_BUFG",
        "_IBUF",
        "_OBUF",
        "_BUFG",
        "_fast",
        "_Z",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            return stripped.to_owned();
        }
    }
    s.to_owned()
}

fn strip_one_tool_suffix(s: &str) -> String {
    // Strip Vivado's `_reg_n_<digits>_` register naming (e.g. `D_dmin_q_reg_n_0_[31]`),
    // keeping `_reg` intact for the next iteration. Does NOT strip `_i_<N>_n_0` LUT nets.
    if let Some(idx) = s.rfind("_reg_n_") {
        let rest = &s[idx + "_reg_n_".len()..];
        if let Some(digits) = rest.strip_suffix('_')
            && !digits.is_empty()
            && digits.chars().all(|c| c.is_ascii_digit())
        {
            return format!("{}_reg", &s[..idx]);
        }
    }
    // Strip trailing `_RN<alnum>` (Synplify net suffix)
    if let Some(idx) = s.rfind("_RN")
        && s[idx + 3..].len() >= 2
        && s[idx + 3..].chars().all(|c| c.is_ascii_alphanumeric())
    {
        return s[..idx].to_owned();
    }
    strip_one_register_or_buf_suffix(s)
}

#[cfg(test)]
mod tests {
    use lucid_sv::{InstanceName, ModuleName, NameMap, SignalName, SignalShape, StructFieldShape};

    use super::{NameMapResolver, apply_name_map_to_timing};
    use crate::timing_model::{ResolvedEndpointConfidence, TimingHop, TimingPath, TimingSummary};

    fn sample_name_map() -> NameMap {
        NameMap {
            modules: vec![
                ModuleName {
                    lucid_module: "alchitry_top".to_owned(),
                    lucid_file: "source/alchitry_top.luc".to_owned(),
                    sv_module: "alchitry_top".to_owned(),
                    sv_file: "alchitry_top.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "clk".to_owned(),
                            sv_name: "clk".to_owned(),
                            kind: "Input".to_owned(),
                            start: 20,
                            end: 23,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "cnt.q".to_owned(),
                            sv_name: "D_cnt_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 50,
                            end: 53,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: vec![
                        InstanceName {
                            lucid_name: "alu".to_owned(),
                            sv_name: "alu".to_owned(),
                            lucid_module: "alu_core".to_owned(),
                            sv_module: "alu_core".to_owned(),
                            array_dims: 0,
                            start: 80,
                            end: 83,
                        },
                        InstanceName {
                            lucid_name: "lanes".to_owned(),
                            sv_name: "lanes".to_owned(),
                            lucid_module: "alu_core".to_owned(),
                            sv_module: "alu_core".to_owned(),
                            array_dims: 1,
                            start: 100,
                            end: 105,
                        },
                        InstanceName {
                            lucid_name: "mig".to_owned(),
                            sv_name: "mig".to_owned(),
                            lucid_module: "mig_7series_0".to_owned(),
                            sv_module: "mig_7series_0".to_owned(),
                            array_dims: 0,
                            start: 120,
                            end: 123,
                        },
                    ],
                    timing_constraints: Vec::new(),
                },
                ModuleName {
                    lucid_module: "alu_core".to_owned(),
                    lucid_file: "source/alu_core.luc".to_owned(),
                    sv_module: "alu_core".to_owned(),
                    sv_file: "alu_core.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "acc.q".to_owned(),
                            sv_name: "D_acc_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 30,
                            end: 33,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "res.q".to_owned(),
                            sv_name: "D_res_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 45,
                            end: 48,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
            ],
            sv_modules: Vec::new(),
        }
    }

    #[test]
    fn resolves_vivado_nextpnr_arrayed_and_ip_core_paths() {
        let map = sample_name_map();
        let resolver = NameMapResolver::new(&map, Some("alchitry_top"));

        // Vivado hierarchical register with replication suffix
        let vivado = resolver
            .resolve("alu/D_acc_q_reg_rep[31]/C")
            .expect("should resolve vivado reg");
        assert_eq!(vivado.display, "alu.acc.q[31]");
        assert_eq!(vivado.file.as_deref(), Some("source/alu_core.luc"));
        assert_eq!(vivado.start, Some(30));
        assert_eq!(vivado.confidence, ResolvedEndpointConfidence::Exact);

        // Vivado arrayed Lucid instance (`forLoop_idx_0_lanes[2].lanes/...`)
        let arrayed = resolver
            .resolve("forLoop_idx_0_lanes[2].lanes/D_res_q_reg[7]/D")
            .expect("should resolve arrayed instance");
        assert_eq!(arrayed.display, "lanes[2].res.q[7]");
        assert_eq!(arrayed.file.as_deref(), Some("source/alu_core.luc"));

        // Yosys / nextpnr cell naming
        let nextpnr = resolver
            .resolve("D_cnt_q[0]$_DFF_P_.Q")
            .expect("should resolve nextpnr cell");
        assert_eq!(nextpnr.display, "cnt.q[0]");
        assert_eq!(nextpnr.file.as_deref(), Some("source/alchitry_top.luc"));

        // External / IP core instance
        let ip = resolver
            .resolve("mig/u_ddr3_infrastructure/rst_reg/C")
            .expect("should resolve IP core");
        assert_eq!(ip.confidence, ResolvedEndpointConfidence::IpCore);
        assert!(ip.display.contains("mig_7series_0"));
        assert_eq!(ip.file.as_deref(), Some("source/alchitry_top.luc"));
    }

    #[test]
    fn computes_module_hotspots_sorted_by_failing_count_and_worst_slack() {
        let map = sample_name_map();
        let mut summary = TimingSummary {
            paths: vec![
                TimingPath {
                    slack_ns: Some(-1.2),
                    source: "alu/D_acc_q_reg[0]/C".to_owned(),
                    destination: "alu/D_res_q_reg[0]/D".to_owned(),
                    ..TimingPath::default()
                },
                TimingPath {
                    slack_ns: Some(-0.8),
                    source: "alu/D_acc_q_reg[1]/C".to_owned(),
                    destination: "alu/D_res_q_reg[1]/D".to_owned(),
                    ..TimingPath::default()
                },
                TimingPath {
                    slack_ns: Some(-0.4),
                    source: "D_cnt_q[0]$_DFF_P_.Q".to_owned(),
                    destination: "D_cnt_q[1]$_DFF_P_.D".to_owned(),
                    ..TimingPath::default()
                },
            ],
            ..TimingSummary::default()
        };

        apply_name_map_to_timing(&mut summary, &map, Some("alchitry_top"));
        assert_eq!(summary.module_hotspots.len(), 2);
        assert_eq!(summary.module_hotspots[0].instance_path, "alu");
        assert_eq!(summary.module_hotspots[0].failing_paths, 2);
        assert_eq!(summary.module_hotspots[0].worst_slack_ns, Some(-1.2));
        assert_eq!(summary.module_hotspots[1].instance_path, "alchitry_top");
        assert_eq!(summary.module_hotspots[1].failing_paths, 1);
    }

    #[test]
    fn resolves_non_first_root_multidim_arrays_escaped_names_yosys_abc_and_in_out_ports() {
        // Put leaf submodules BEFORE `alchitry_top` (as alphabetical sorting does in lucid_sv).
        let map = NameMap {
            modules: vec![
                ModuleName {
                    lucid_module: "adder_leaf".to_owned(),
                    lucid_file: "source/adder_leaf.luc".to_owned(),
                    sv_module: "adder_leaf".to_owned(),
                    sv_file: "adder_leaf.sv".to_owned(),
                    signals: vec![SignalName {
                        lucid_name: "res.q".to_owned(),
                        sv_name: "D_res_q".to_owned(),
                        kind: "DffQ".to_owned(),
                        start: 45,
                        end: 48,
                        shape: None,
                        dims: Vec::new(),
                        signed: false,
                    }],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
                ModuleName {
                    lucid_module: "edge_detector".to_owned(),
                    lucid_file: "source/edge_detector.luc".to_owned(),
                    sv_module: "edge_detector".to_owned(),
                    sv_file: "edge_detector.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "in".to_owned(),
                            sv_name: "in".to_owned(),
                            kind: "Input".to_owned(),
                            start: 12,
                            end: 14,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "out".to_owned(),
                            sv_name: "out".to_owned(),
                            kind: "Output".to_owned(),
                            start: 20,
                            end: 23,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
                ModuleName {
                    lucid_module: "alchitry_top".to_owned(),
                    lucid_file: "source/alchitry_top.luc".to_owned(),
                    sv_module: "alchitry_top".to_owned(),
                    sv_file: "alchitry_top.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "cnt.q".to_owned(),
                            sv_name: "D_cnt_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 50,
                            end: 55,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "out".to_owned(),
                            sv_name: "out".to_owned(),
                            kind: "Output".to_owned(),
                            start: 60,
                            end: 63,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: vec![
                        InstanceName {
                            lucid_name: "grid".to_owned(),
                            sv_name: "grid".to_owned(),
                            lucid_module: "adder_leaf".to_owned(),
                            sv_module: "adder_leaf".to_owned(),
                            array_dims: 2,
                            start: 80,
                            end: 84,
                        },
                        InstanceName {
                            lucid_name: "reg".to_owned(),
                            sv_name: "L_reg".to_owned(),
                            lucid_module: "adder_leaf".to_owned(),
                            sv_module: "adder_leaf".to_owned(),
                            array_dims: 1,
                            start: 90,
                            end: 93,
                        },
                        InstanceName {
                            lucid_name: "edge_det".to_owned(),
                            sv_name: "edge_det".to_owned(),
                            lucid_module: "edge_detector".to_owned(),
                            sv_module: "edge_detector".to_owned(),
                            array_dims: 0,
                            start: 100,
                            end: 108,
                        },
                    ],
                    timing_constraints: Vec::new(),
                },
            ],
            sv_modules: Vec::new(),
        };

        // `top_sv_module = None` (as used by `read_build_reports`) must infer `alchitry_top`, not `adder_leaf`.
        let resolver = NameMapResolver::new(&map, None);

        // 2D arrayed instance
        let multidim = resolver
            .resolve("forLoop_idx_0_grid[1]/forLoop_idx_1_grid[3]/grid/D_res_q_reg[7]/D")
            .expect("should resolve 2D arrayed instance");
        assert_eq!(multidim.display, "grid[1][3].res.q[7]");
        assert_eq!(multidim.file.as_deref(), Some("source/adder_leaf.luc"));

        // SV-escaped reserved-word arrayed instance (`reg` -> `L_reg`)
        let escaped = resolver
            .resolve("forLoop_idx_0_reg[2].L_reg/D_res_q_reg[0]/Q")
            .expect("should resolve SV-escaped arrayed instance");
        assert_eq!(escaped.display, "reg[2].res.q[0]");
        assert_eq!(escaped.confidence, ResolvedEndpointConfidence::Exact);

        // Yosys `$abc$...` net names both at top level and inside submodules
        let yosys_top = resolver
            .resolve("$abc$123$D_cnt_q[4]")
            .expect("should fuzzy-resolve top-level Yosys $abc net");
        assert_eq!(yosys_top.display, "cnt.q[4]");

        let yosys_sub = resolver
            .resolve("forLoop_idx_0_reg[1].L_reg/$abc$456$D_res_q[2]")
            .expect("should fuzzy-resolve submodule Yosys $abc net");
        assert_eq!(yosys_sub.display, "reg[1].res.q[2]");

        // Ports named `in` and `out` must not be stripped as primitive pin suffixes
        let edge_out = resolver
            .resolve("edge_det/out")
            .expect("should resolve `out` signal inside submodule");
        assert_eq!(edge_out.display, "edge_det.out");
        assert_eq!(edge_out.confidence, ResolvedEndpointConfidence::Exact);

        let edge_in = resolver
            .resolve("edge_det.in")
            .expect("should resolve `in` signal inside dot-separated submodule");
        assert_eq!(edge_in.display, "edge_det.in");

        let top_out = resolver
            .resolve("out")
            .expect("should resolve top-level `out` port");
        assert_eq!(top_out.display, "out");

        // Unresolved synthesized cell inside submodule should have `start: None, end: None`
        let mod_only = resolver
            .resolve("edge_det/synth_carry_chain_0/CO")
            .expect("should resolve to ModuleOnly");
        assert_eq!(mod_only.confidence, ResolvedEndpointConfidence::ModuleOnly);
        assert_eq!(mod_only.start, None);
        assert_eq!(mod_only.end, None);
        assert!(!mod_only.has_meaningful_name());
    }

    #[test]
    fn resolves_struct_and_array_bit_indices_and_keeps_raw_for_module_only() {
        let p2d_shape = SignalShape::Struct {
            fields: vec![
                StructFieldShape {
                    name: "x".to_owned(),
                    shape: SignalShape::Bits { width: 16 },
                },
                StructFieldShape {
                    name: "y".to_owned(),
                    shape: SignalShape::Bits { width: 16 },
                },
            ],
        };
        let nested_array_shape = SignalShape::Array {
            len: 32,
            elem: Box::new(SignalShape::Struct {
                fields: vec![StructFieldShape {
                    name: "d".to_owned(),
                    shape: p2d_shape.clone(),
                }],
            }),
        };

        let map = NameMap {
            modules: vec![
                ModuleName {
                    lucid_module: "alchitry_top".to_owned(),
                    lucid_file: "source/alchitry_top.luc".to_owned(),
                    sv_module: "alchitry_top".to_owned(),
                    sv_file: "alchitry_top.sv".to_owned(),
                    signals: Vec::new(),
                    instances: vec![
                        InstanceName {
                            lucid_name: "proj".to_owned(),
                            sv_name: "proj".to_owned(),
                            lucid_module: "projector".to_owned(),
                            sv_module: "projector".to_owned(),
                            array_dims: 0,
                            start: 10,
                            end: 14,
                        },
                        InstanceName {
                            lucid_name: "mig".to_owned(),
                            sv_name: "mig".to_owned(),
                            lucid_module: "mig_7series_0".to_owned(),
                            sv_module: "mig_7series_0".to_owned(),
                            array_dims: 0,
                            start: 20,
                            end: 23,
                        },
                    ],
                    timing_constraints: Vec::new(),
                },
                ModuleName {
                    lucid_module: "projector".to_owned(),
                    lucid_file: "source/projector.luc".to_owned(),
                    sv_module: "projector".to_owned(),
                    sv_file: "projector.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "dmin.q".to_owned(),
                            sv_name: "D_dmin_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 30,
                            end: 34,
                            shape: Some(nested_array_shape),
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "pmin.q".to_owned(),
                            sv_name: "D_pmin_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 40,
                            end: 44,
                            shape: Some(p2d_shape),
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
            ],
            sv_modules: Vec::new(),
        };

        let resolver = NameMapResolver::new(&map, Some("alchitry_top"));

        // Array-of-struct multi-dim bracket `[31][0]` -> `[31].d.y[0]` (last struct field is LSB)
        let arr_struct = resolver
            .resolve("proj/D_dmin_q_reg[31][0]/Q")
            .expect("should resolve array of structs");
        assert_eq!(arr_struct.display, "proj.dmin.q[31].d.y[0]");
        assert!(arr_struct.has_meaningful_name());

        // Flattened bit index across array of structs (`32` -> elem 1, bit 0 -> `[1].d.y[0]`)
        let flat_arr = resolver
            .resolve("proj/D_dmin_q_reg_n_0_[32]")
            .expect("should resolve flattened array of structs");
        assert_eq!(flat_arr.display, "proj.dmin.q[1].d.y[0]");

        // Scalar struct flat bit indices (`p2d`: `y` in bits 0..15, `x` in bits 16..31)
        let pmin_y0 = resolver
            .resolve("proj/D_pmin_q_reg[0]/Q")
            .expect("should resolve pmin bit 0");
        assert_eq!(pmin_y0.display, "proj.pmin.q.y[0]");

        let pmin_x15 = resolver
            .resolve("proj/D_pmin_q_reg_repN[31]/Q")
            .expect("should resolve pmin bit 31 with _repN");
        assert_eq!(pmin_x15.display, "proj.pmin.q.x[15]");

        // Named struct field brackets
        let named = resolver
            .resolve("proj/D_pmin_q_reg[y][3]/D")
            .expect("should resolve named struct bracket");
        assert_eq!(named.display, "proj.pmin.q.y[3]");

        // Post-bracket register replication/duplication suffixes STILL resolve to the exact struct bit
        let post_rep = resolver
            .resolve("proj/D_pmin_q_reg[31]_repN_1/Q")
            .expect("should resolve post-bracket _repN_1");
        assert_eq!(post_rep.display, "proj.pmin.q.x[15]");
        assert_eq!(post_rep.confidence, ResolvedEndpointConfidence::Exact);

        let post_dup = resolver
            .resolve("proj/D_pmin_q_reg[31]__0/Q")
            .expect("should resolve post-bracket __0");
        assert_eq!(post_dup.display, "proj.pmin.q.x[15]");
        assert_eq!(post_dup.confidence, ResolvedEndpointConfidence::Exact);

        // Vivado synthesized sub-buses (`_3[1]`), combinational LUTs (`_i_3`), internal nets
        // (`_i_3_n_0`), and shape-mismatched brackets must NOT be mis-translated as the register
        for bogus in [
            "proj/D_pmin_q_reg[31]_3[1]",
            "proj/D_pmin_q_reg[31]_i_3/O",
            "proj/D_pmin_q_reg[31]_i_3_n_0",
            "proj/D_pmin_q_reg[31][0]/Q",
            "proj/D_pmin_q_reg[64]/Q",
        ] {
            let res = resolver
                .resolve(bogus)
                .expect("should still map to enclosing module");
            assert_eq!(
                res.confidence,
                ResolvedEndpointConfidence::ModuleOnly,
                "expected ModuleOnly for synthesized/mismatched `{bogus}`, got {res:?}"
            );
            assert!(!res.has_meaningful_name());
        }

        // ModuleOnly and IpCore must NOT override raw display names on TimingPath / TimingHop
        let mut summary = TimingSummary {
            paths: vec![TimingPath {
                source: "proj/p_0_in_reg_i_1/O".to_owned(),
                destination: "mig/u_ddr/rst_reg/D".to_owned(),
                hops: vec![
                    TimingHop {
                        resource: "proj/D_pmin_q_reg[16]/Q".to_owned(),
                        ..TimingHop::default()
                    },
                    TimingHop {
                        resource: "proj/synth_lut_42/O".to_owned(),
                        ..TimingHop::default()
                    },
                ],
                ..TimingPath::default()
            }],
            ..TimingSummary::default()
        };
        apply_name_map_to_timing(&mut summary, &map, Some("alchitry_top"));
        let path = &summary.paths[0];
        assert_eq!(path.translated_source(), None);
        assert_eq!(path.display_source(), "proj/p_0_in_reg_i_1/O");
        assert_eq!(path.translated_destination(), None);
        assert_eq!(path.display_destination(), "mig/u_ddr/rst_reg/D");
        assert_eq!(path.hops[0].translated_name(), Some("proj.pmin.q.x[0]"));
        assert_eq!(path.hops[0].display_name(), "proj.pmin.q.x[0]");
        assert_eq!(path.hops[1].translated_name(), None);
        assert_eq!(path.hops[1].display_name(), "proj/synth_lut_42/O");
    }

    #[test]
    fn hotspots_ignore_passing_hold_but_include_failing_hold() {
        let map = sample_name_map();
        let mut summary = TimingSummary {
            paths: vec![
                // `alu`: comfortable passing setup (+1.5 ns) + tight passing hold (+0.03 ns)
                TimingPath {
                    check_type: crate::timing_model::TimingCheckType::Setup,
                    slack_ns: Some(1.5),
                    source: "alu/D_acc_q_reg[0]/C".to_owned(),
                    destination: "alu/D_res_q_reg[0]/D".to_owned(),
                    ..TimingPath::default()
                },
                TimingPath {
                    check_type: crate::timing_model::TimingCheckType::Hold,
                    slack_ns: Some(0.03),
                    source: "alu/D_acc_q_reg[1]/C".to_owned(),
                    destination: "alu/D_res_q_reg[1]/D".to_owned(),
                    ..TimingPath::default()
                },
                // `lanes[0]`: only passing hold -> should not appear in hotspots
                TimingPath {
                    check_type: crate::timing_model::TimingCheckType::Hold,
                    slack_ns: Some(0.05),
                    source: "forLoop_idx_0_lanes[0].lanes/D_acc_q_reg[0]/C".to_owned(),
                    destination: "forLoop_idx_0_lanes[0].lanes/D_res_q_reg[0]/D".to_owned(),
                    ..TimingPath::default()
                },
                // `alchitry_top`: failing hold (-0.15 ns) -> must appear in hotspots
                TimingPath {
                    check_type: crate::timing_model::TimingCheckType::Hold,
                    slack_ns: Some(-0.15),
                    source: "D_cnt_q[0]$_DFF_P_.Q".to_owned(),
                    destination: "D_cnt_q[1]$_DFF_P_.D".to_owned(),
                    ..TimingPath::default()
                },
            ],
            ..TimingSummary::default()
        };

        apply_name_map_to_timing(&mut summary, &map, Some("alchitry_top"));
        assert_eq!(summary.module_hotspots.len(), 2);
        assert_eq!(summary.module_hotspots[0].instance_path, "alchitry_top");
        assert_eq!(summary.module_hotspots[0].failing_paths, 1);
        assert_eq!(summary.module_hotspots[0].total_paths, 1);
        assert_eq!(summary.module_hotspots[0].worst_slack_ns, Some(-0.15));

        assert_eq!(summary.module_hotspots[1].instance_path, "alu");
        assert_eq!(summary.module_hotspots[1].failing_paths, 0);
        assert_eq!(summary.module_hotspots[1].total_paths, 1);
        assert_eq!(summary.module_hotspots[1].worst_slack_ns, Some(1.5));
    }

    #[test]
    fn apply_name_map_and_finalize_resolve_hls_paths_and_populate_worst_path() {
        let map = NameMap {
            modules: vec![
                // Earlier RTL module sharing `acc` and `y` names must NOT shadow HLS modules.
                ModuleName {
                    lucid_module: "rtl_decoy".to_owned(),
                    lucid_file: "source/rtl_decoy.luc".to_owned(),
                    sv_module: "rtl_decoy".to_owned(),
                    sv_file: "rtl_decoy.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "acc".to_owned(),
                            sv_name: "D_acc_q".to_owned(),
                            kind: "Dff".to_owned(),
                            start: 1,
                            end: 4,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "y".to_owned(),
                            sv_name: "y".to_owned(),
                            kind: "Output".to_owned(),
                            start: 5,
                            end: 6,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: vec![],
                    timing_constraints: vec![],
                },
                ModuleName {
                    lucid_module: "alchitry_top".to_owned(),
                    lucid_file: "source/alchitry_top.luc".to_owned(),
                    sv_module: "alchitry_top".to_owned(),
                    sv_file: "alchitry_top.sv".to_owned(),
                    signals: vec![SignalName {
                        lucid_name: "flag.q".to_owned(),
                        sv_name: "D_flag_q".to_owned(),
                        kind: "DffQ".to_owned(),
                        start: 50,
                        end: 54,
                        shape: Some(SignalShape::Bits { width: 1 }),
                        dims: Vec::new(),
                        signed: false,
                    }],
                    instances: vec![
                        InstanceName {
                            lucid_name: "dp".to_owned(),
                            sv_name: "dp".to_owned(),
                            lucid_module: "dot_product".to_owned(),
                            sv_module: "dot_product__LEN_64".to_owned(),
                            array_dims: 0,
                            start: 10,
                            end: 20,
                        },
                        InstanceName {
                            lucid_name: "dp_b".to_owned(),
                            sv_name: "dp_b".to_owned(),
                            lucid_module: "other_hls".to_owned(),
                            sv_module: "other_hls".to_owned(),
                            array_dims: 0,
                            start: 21,
                            end: 29,
                        },
                        InstanceName {
                            lucid_name: "pipe".to_owned(),
                            sv_name: "pipe".to_owned(),
                            lucid_module: "mac_pipe".to_owned(),
                            sv_module: "mac_pipe".to_owned(),
                            array_dims: 0,
                            start: 30,
                            end: 40,
                        },
                    ],
                    timing_constraints: vec![],
                },
                ModuleName {
                    lucid_module: "dot_product".to_owned(),
                    lucid_file: "source/dot_product.luc".to_owned(),
                    sv_module: "dot_product__LEN_64".to_owned(),
                    sv_file: "dot_product__LEN_64.sv".to_owned(),
                    signals: vec![
                        SignalName {
                            lucid_name: "prod".to_owned(),
                            sv_name: "_c_V_prod_out".to_owned(),
                            kind: "Var".to_owned(),
                            start: 175,
                            end: 179,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                        SignalName {
                            lucid_name: "acc".to_owned(),
                            sv_name: "_c_V_acc_out".to_owned(),
                            kind: "Var".to_owned(),
                            start: 140,
                            end: 143,
                            shape: None,
                            dims: Vec::new(),
                            signed: false,
                        },
                    ],
                    instances: vec![],
                    timing_constraints: vec![],
                },
                ModuleName {
                    lucid_module: "other_hls".to_owned(),
                    lucid_file: "source/other_hls.luc".to_owned(),
                    sv_module: "other_hls".to_owned(),
                    sv_file: "other_hls.sv".to_owned(),
                    signals: vec![SignalName {
                        lucid_name: "acc".to_owned(),
                        sv_name: "_c_V_acc_out".to_owned(),
                        kind: "Var".to_owned(),
                        start: 240,
                        end: 243,
                        shape: None,
                        dims: Vec::new(),
                        signed: false,
                    }],
                    instances: vec![],
                    timing_constraints: vec![],
                },
                ModuleName {
                    lucid_module: "mac_pipe".to_owned(),
                    lucid_file: "source/mac_pipe.luc".to_owned(),
                    sv_module: "mac_pipe".to_owned(),
                    sv_file: "mac_pipe.sv".to_owned(),
                    signals: vec![SignalName {
                        lucid_name: "y".to_owned(),
                        sv_name: "y".to_owned(),
                        kind: "Output".to_owned(),
                        start: 88,
                        end: 89,
                        shape: None,
                        dims: Vec::new(),
                        signed: false,
                    }],
                    instances: vec![],
                    timing_constraints: vec![],
                },
            ],
            sv_modules: Vec::new(),
        };

        // Leave `worst_path: None` to verify `finalize()` propagates mapped HLS endpoints,
        // and include top-prefixed, second-HLS-module, streaming-pipeline, and combinational hops.
        let mut summary = TimingSummary {
            paths: vec![TimingPath {
                check_type: crate::timing_model::TimingCheckType::Setup,
                slack_ns: Some(-0.42),
                source: "alchitry_top/dp/V_prod/out_reg[15]/C".to_owned(),
                destination: "dp_b/V_acc/out_reg[7]/D".to_owned(),
                hops: vec![
                    crate::timing_model::TimingHop {
                        resource: "pipe/_skid_y_reg[31]/C".to_owned(),
                        ..Default::default()
                    },
                    crate::timing_model::TimingHop {
                        resource: "dp/V_prod/out_reg[15]_i_1/O".to_owned(),
                        ..Default::default()
                    },
                    crate::timing_model::TimingHop {
                        resource: "dp/V_prod/out_reg_i_1/O".to_owned(),
                        ..Default::default()
                    },
                ],
                ..TimingPath::default()
            }],
            worst_path: None,
            ..TimingSummary::default()
        };

        apply_name_map_to_timing(&mut summary, &map, Some("alchitry_top"));
        summary.finalize();

        let path = &summary.paths[0];
        assert_eq!(path.display_source(), "dp.prod[15]");
        assert_eq!(path.display_destination(), "dp_b.acc[7]");
        let src_loc = path.source_lucid.as_ref().unwrap();
        assert_eq!(src_loc.confidence, ResolvedEndpointConfidence::Exact);
        assert_eq!(src_loc.instance_path, vec!["dp".to_owned()]);
        assert_eq!(src_loc.file.as_deref(), Some("source/dot_product.luc"));
        assert_eq!(src_loc.start, Some(175));

        let dst_loc = path.destination_lucid.as_ref().unwrap();
        assert_eq!(dst_loc.confidence, ResolvedEndpointConfidence::Exact);
        assert_eq!(dst_loc.module.as_deref(), Some("other_hls"));
        assert_eq!(dst_loc.file.as_deref(), Some("source/other_hls.luc"));
        assert_eq!(dst_loc.start, Some(240));

        assert_eq!(path.hops[0].display_name(), "pipe.y[31]");
        assert_eq!(
            path.hops[0].lucid.as_ref().unwrap().file.as_deref(),
            Some("source/mac_pipe.luc")
        );
        // Combinational cells inside Calyx register hierarchy must NOT resolve as Exact.
        assert_eq!(path.hops[1].translated_name(), None);
        assert_eq!(path.hops[2].translated_name(), None);

        let worst = summary.worst_path.as_ref().expect("finalized worst_path");
        assert_eq!(
            worst.lucid_source.as_ref().map(|e| e.display.as_str()),
            Some("dp.prod[15]")
        );
        assert_eq!(
            worst.lucid_destination.as_ref().map(|e| e.display.as_str()),
            Some("dp_b.acc[7]")
        );
        assert_eq!(summary.module_hotspots.len(), 1);
        assert_eq!(summary.module_hotspots[0].instance_path, "dp_b");
        assert_eq!(summary.module_hotspots[0].failing_paths, 1);

        // Combinational LUT on `worst_path` must stay unmapped instead of loosely resolving.
        let mut comb_summary = TimingSummary {
            worst_path: Some(crate::timing_model::TimingPathSummary {
                source: Some("D_flag_q_reg_i_1/O".to_owned()),
                destination: Some("dp/V_prod/out_reg[15]_i_1/O".to_owned()),
                ..Default::default()
            }),
            ..TimingSummary::default()
        };
        apply_name_map_to_timing(&mut comb_summary, &map, Some("alchitry_top"));
        let comb_worst = comb_summary.worst_path.as_ref().unwrap();
        assert_eq!(comb_worst.lucid_source, None);
        assert_eq!(comb_worst.lucid_destination, None);
    }

    #[test]
    fn resolves_pure_sv_top_generate_blocks_structs_sv_to_lucid_and_ip_cores() {
        let pkt_shape = SignalShape::Struct {
            fields: vec![
                StructFieldShape {
                    name: "hdr".to_owned(),
                    shape: SignalShape::Bits { width: 4 },
                },
                StructFieldShape {
                    name: "data".to_owned(),
                    shape: SignalShape::Bits { width: 8 },
                },
            ],
        };
        let map = NameMap {
            modules: vec![ModuleName {
                lucid_module: "counter".to_owned(),
                lucid_file: "source/counter.luc".to_owned(),
                sv_module: "counter__WIDTH_16".to_owned(),
                sv_file: "counter__WIDTH_16.sv".to_owned(),
                signals: vec![SignalName {
                    lucid_name: "cnt.q".to_owned(),
                    sv_name: "D_cnt_q".to_owned(),
                    kind: "DffQ".to_owned(),
                    start: 110,
                    end: 113,
                    shape: Some(SignalShape::Bits { width: 16 }),
                    dims: vec![16],
                    signed: false,
                }],
                instances: Vec::new(),
                timing_constraints: Vec::new(),
            }],
            sv_modules: vec![
                // Synthetic dispatch wrapper emitted by lucid_sv for parameterized Lucid child
                ModuleName {
                    lucid_module: "counter".to_owned(),
                    lucid_file: "source/counter.luc".to_owned(),
                    sv_module: "counter".to_owned(),
                    sv_file: "counter.sv".to_owned(),
                    signals: Vec::new(),
                    instances: vec![InstanceName {
                        lucid_name: "gen_m0.u_mono".to_owned(),
                        sv_name: "gen_m0.u_mono".to_owned(),
                        lucid_module: "counter".to_owned(),
                        sv_module: "counter__WIDTH_16".to_owned(),
                        array_dims: 0,
                        start: 0,
                        end: 0,
                    }],
                    timing_constraints: Vec::new(),
                },
                ModuleName {
                    lucid_module: "worker".to_owned(),
                    lucid_file: "source/worker.sv".to_owned(),
                    sv_module: "worker".to_owned(),
                    sv_file: "source/worker.sv".to_owned(),
                    signals: vec![SignalName {
                        lucid_name: "pkt".to_owned(),
                        sv_name: "pkt".to_owned(),
                        kind: "Signal".to_owned(),
                        start: 42,
                        end: 45,
                        shape: Some(pkt_shape),
                        dims: vec![12],
                        signed: false,
                    }],
                    instances: Vec::new(),
                    timing_constraints: Vec::new(),
                },
                ModuleName {
                    lucid_module: "sv_top".to_owned(),
                    lucid_file: "source/sv_top.sv".to_owned(),
                    sv_module: "sv_top".to_owned(),
                    sv_file: "source/sv_top.sv".to_owned(),
                    signals: vec![SignalName {
                        lucid_name: "accum".to_owned(),
                        sv_name: "accum".to_owned(),
                        kind: "Signal".to_owned(),
                        start: 24,
                        end: 29,
                        shape: Some(SignalShape::Bits { width: 8 }),
                        dims: vec![8],
                        signed: false,
                    }],
                    instances: vec![
                        InstanceName {
                            lucid_name: "gen_lane.u_work".to_owned(),
                            sv_name: "gen_lane.u_work".to_owned(),
                            lucid_module: "worker".to_owned(),
                            sv_module: "worker".to_owned(),
                            array_dims: 0,
                            start: 60,
                            end: 75,
                        },
                        InstanceName {
                            lucid_name: "u_cnt".to_owned(),
                            sv_name: "u_cnt".to_owned(),
                            lucid_module: "counter".to_owned(),
                            sv_module: "counter".to_owned(),
                            array_dims: 0,
                            start: 80,
                            end: 95,
                        },
                        InstanceName {
                            lucid_name: "u_clk_wiz".to_owned(),
                            sv_name: "u_clk_wiz".to_owned(),
                            lucid_module: "clk_wiz_0".to_owned(),
                            sv_module: "clk_wiz_0".to_owned(),
                            array_dims: 0,
                            start: 100,
                            end: 120,
                        },
                    ],
                    timing_constraints: Vec::new(),
                },
            ],
        };

        // `infer_top_sv_module` must discover `sv_top` even when `modules` has only Lucid children.
        let resolver = NameMapResolver::new(&map, None);

        // 1. Direct register in SV top
        let top_reg = resolver.resolve("accum_reg[3]/C").expect("sv_top reg");
        assert_eq!(top_reg.display, "accum[3]");
        assert_eq!(top_reg.file.as_deref(), Some("source/sv_top.sv"));
        assert_eq!(top_reg.start, Some(24));
        assert_eq!(top_reg.confidence, ResolvedEndpointConfidence::Exact);

        // 2. SV generate block -> SV submodule packed struct flat bit decoding
        let gen_sig = resolver
            .resolve("gen_lane[2]/u_work/pkt_reg[9]/D")
            .expect("generate SV submodule signal");
        assert_eq!(gen_sig.display, "gen_lane[2].u_work.pkt.hdr[1]");
        assert_eq!(gen_sig.instance_path, vec!["gen_lane[2].u_work".to_owned()]);
        assert_eq!(gen_sig.file.as_deref(), Some("source/worker.sv"));
        assert_eq!(gen_sig.start, Some(42));
        assert_eq!(gen_sig.confidence, ResolvedEndpointConfidence::Exact);

        // 3. SV top -> monomorphized Lucid submodule via transparent dispatch wrapper
        let lucid_child = resolver
            .resolve("u_cnt/gen_m0.u_mono/D_cnt_q_reg[15]/C")
            .expect("monomorphized Lucid child under SV top");
        assert_eq!(lucid_child.display, "u_cnt.cnt.q[15]");
        assert_eq!(lucid_child.instance_path, vec!["u_cnt".to_owned()]);
        assert_eq!(lucid_child.module.as_deref(), Some("counter"));
        assert_eq!(lucid_child.file.as_deref(), Some("source/counter.luc"));
        assert_eq!(lucid_child.start, Some(110));
        assert_eq!(lucid_child.confidence, ResolvedEndpointConfidence::Exact);

        // 4. Combinational cell inside user SV submodule -> ModuleOnly (NOT IpCore!)
        let sv_comb = resolver
            .resolve("gen_lane[0]/u_work/comb_lut_i_1/O")
            .expect("user SV submodule comb cell");
        assert_eq!(sv_comb.confidence, ResolvedEndpointConfidence::ModuleOnly);
        assert_eq!(sv_comb.file.as_deref(), Some("source/worker.sv"));

        // 5. Opaque IP core under SV top -> IpCore pointing to instantiation site in sv_top.sv
        let ip = resolver
            .resolve("u_clk_wiz/inst/mmcm_adv_inst/CLKOUT0")
            .expect("opaque IP core under SV top");
        assert_eq!(ip.confidence, ResolvedEndpointConfidence::IpCore);
        assert_eq!(ip.file.as_deref(), Some("source/sv_top.sv"));
        assert_eq!(ip.start, Some(100));
    }

    #[test]
    fn resolves_lucid_top_instantiating_user_sv_submodule() {
        let map = NameMap {
            modules: vec![ModuleName {
                lucid_module: "alchitry_top".to_owned(),
                lucid_file: "source/alchitry_top.luc".to_owned(),
                sv_module: "alchitry_top".to_owned(),
                sv_file: "alchitry_top.sv".to_owned(),
                signals: Vec::new(),
                instances: vec![InstanceName {
                    lucid_name: "u_sv_alu".to_owned(),
                    sv_name: "M_u_sv_alu".to_owned(),
                    lucid_module: "sv_alu".to_owned(),
                    sv_module: "sv_alu".to_owned(),
                    array_dims: 0,
                    start: 55,
                    end: 70,
                }],
                timing_constraints: Vec::new(),
            }],
            sv_modules: vec![ModuleName {
                lucid_module: "sv_alu".to_owned(),
                lucid_file: "source/sv_alu.sv".to_owned(),
                sv_module: "sv_alu".to_owned(),
                sv_file: "sv_alu.sv".to_owned(),
                signals: vec![SignalName {
                    lucid_name: "result".to_owned(),
                    sv_name: "result".to_owned(),
                    kind: "Signal".to_owned(),
                    start: 88,
                    end: 94,
                    shape: Some(SignalShape::Bits { width: 16 }),
                    dims: vec![16],
                    signed: false,
                }],
                instances: Vec::new(),
                timing_constraints: Vec::new(),
            }],
        };

        let resolver = NameMapResolver::new(&map, Some("alchitry_top"));
        let loc = resolver
            .resolve("M_u_sv_alu/result_reg[7]/Q")
            .expect("SV child under Lucid top");
        assert_eq!(loc.display, "u_sv_alu.result[7]");
        assert_eq!(loc.instance_path, vec!["u_sv_alu".to_owned()]);
        assert_eq!(loc.module.as_deref(), Some("sv_alu"));
        assert_eq!(loc.file.as_deref(), Some("source/sv_alu.sv"));
        assert_eq!(loc.start, Some(88));
        assert_eq!(loc.confidence, ResolvedEndpointConfidence::Exact);
    }
}
