use std::collections::{BTreeMap, HashMap};

use lucid_sv::{InstanceName, ModuleName, NameMap, SignalName};

use crate::timing_model::{
    ModuleTimingHotspot, ResolvedEndpointConfidence, ResolvedLucidLocation, TimingSummary,
};

pub struct NameMapResolver<'a> {
    modules_by_sv: HashMap<&'a str, &'a ModuleName>,
    top_sv_module: Option<&'a str>,
}

impl<'a> NameMapResolver<'a> {
    pub fn new(name_map: &'a NameMap, top_sv_module: Option<&'a str>) -> Self {
        let mut modules_by_sv = HashMap::new();
        for module in &name_map.modules {
            modules_by_sv.insert(module.sv_module.as_str(), module);
            modules_by_sv.insert(module.lucid_module.as_str(), module);
        }
        let top_sv_module = top_sv_module.or_else(|| {
            name_map
                .modules
                .first()
                .map(|module| module.sv_module.as_str())
        });
        Self {
            modules_by_sv,
            top_sv_module,
        }
    }

    pub fn resolve(&self, raw: &str) -> Option<ResolvedLucidLocation> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let top_module = self
            .top_sv_module
            .and_then(|top| self.modules_by_sv.get(top).copied())?;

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
                // If the next segment is the actual instance name, consume it together;
                // otherwise try matching `for_inst` directly.
                if idx + 1 < segments.len() {
                    let next_base = strip_brackets(&segments[idx + 1]).0;
                    if next_base == for_inst {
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
                    if let Some(child) = self.modules_by_sv.get(inst.sv_module.as_str()).copied() {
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

            let is_last = idx + 1 == segments.len();
            let (base, bracket) = strip_brackets(seg);

            if !is_last && let Some(inst) = find_instance(current_module, base) {
                if let Some(bracket) = bracket {
                    pending_indices.push(bracket.to_owned());
                }
                let display_inst = format_instance_with_indices(&inst.lucid_name, &pending_indices);
                pending_indices.clear();
                instance_path.push(display_inst);
                last_inst = Some((inst, current_module));
                if let Some(child) = self.modules_by_sv.get(inst.sv_module.as_str()).copied() {
                    current_module = child;
                    idx += 1;
                    continue;
                } else {
                    return Some(build_ip_core_location(&instance_path, inst, current_module));
                }
            }

            // Try matching a signal inside `current_module` (even if there is a trailing pin segment).
            if let Some((signal, bit_index)) = match_signal_in_module(current_module, seg) {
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
            if is_last && let Some(inst) = find_instance(current_module, base) {
                if let Some(bracket) = bracket {
                    pending_indices.push(bracket.to_owned());
                }
                let display_inst = format_instance_with_indices(&inst.lucid_name, &pending_indices);
                instance_path.push(display_inst);
                let is_lucid = self.modules_by_sv.contains_key(inst.sv_module.as_str());
                return Some(ResolvedLucidLocation {
                    display: instance_path.join("."),
                    module: Some(inst.lucid_module.clone()),
                    instance_path,
                    signal: None,
                    bit_index: None,
                    file: Some(current_module.lucid_file.clone()),
                    start: Some(inst.start),
                    end: Some(inst.end),
                    confidence: if is_lucid {
                        ResolvedEndpointConfidence::ModuleOnly
                    } else {
                        ResolvedEndpointConfidence::IpCore
                    },
                });
            }

            idx += 1;
        }

        // We walked into at least one Lucid submodule instance, even if the leaf cell was a synthesized LUT/carry.
        if !instance_path.is_empty() {
            let (file, start, end) = if !current_module.lucid_file.is_empty() {
                (Some(current_module.lucid_file.clone()), Some(0), Some(0))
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

        // Fallback: if we have a top-level Lucid module, check if the raw string embeds any known signal name
        // (e.g. Vivado `D_acc_q_reg[0]_i_2/O` or Yosys `$abc$...$D_acc_q[0]`).
        if let Some((signal, bit_index)) = fuzzy_match_signal(current_module, trimmed) {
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

        None
    }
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
    summary.module_hotspots = compute_module_hotspots(summary);
}

pub fn compute_module_hotspots(summary: &TimingSummary) -> Vec<ModuleTimingHotspot> {
    let mut by_key: BTreeMap<String, ModuleTimingHotspot> = BTreeMap::new();
    for path in &summary.paths {
        let loc = path
            .destination_lucid
            .as_ref()
            .or(path.source_lucid.as_ref());
        let (instance_path, module_name, file) = if let Some(loc) = loc {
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
        };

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

fn format_instance_with_indices(name: &str, indices: &[String]) -> String {
    if indices.is_empty() {
        name.to_owned()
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
    // Strip Yosys cell suffix such as `$abc$...`, `$_DFF_P_.Q`, `$sdff...`
    // while keeping hierarchical dots before it.
    let mut segments = Vec::new();
    for slash_part in s.split('/') {
        let part = slash_part.trim().trim_start_matches('\\');
        if part.is_empty() || is_pin_suffix(part) {
            continue;
        }
        // Split dot-separated hierarchy (nextpnr / Synplify / Vivado generate blocks),
        // dropping trailing pin tokens like `.Q`, `.D`, `.C`, `.I0`, `.O`.
        let mut dot_parts: Vec<&str> = part.split('.').collect();
        while dot_parts
            .last()
            .is_some_and(|last| last.is_empty() || is_pin_suffix(last))
        {
            dot_parts.pop();
        }
        for dp in dot_parts {
            let cleaned = dp.trim().trim_start_matches('\\');
            if !cleaned.is_empty() && !cleaned.starts_with('$') {
                segments.push(cleaned.to_owned());
            }
        }
    }
    segments
}

fn is_pin_suffix(token: &str) -> bool {
    matches!(
        token,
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
            | "CO[3]"
            | "O[0]"
            | "O[1]"
            | "O[2]"
            | "O[3]"
            | "in"
            | "out"
    )
}

fn strip_brackets(token: &str) -> (&str, Option<&str>) {
    if let Some(open) = token.find('[')
        && let Some(close) = token[open..].rfind(']')
    {
        let end = open + close + 1;
        return (&token[..open], Some(&token[open..end]));
    }
    (token, None)
}

fn match_signal_in_module<'a>(
    module: &'a ModuleName,
    segment: &str,
) -> Option<(&'a SignalName, Option<String>)> {
    // Strip any `$...` Yosys suffix first (e.g. `D_cnt_q[0]$_DFF_P_` -> `D_cnt_q[0]`).
    let before_dollar = segment.split('$').next().unwrap_or(segment);
    let (raw_base, raw_bracket) = strip_brackets(before_dollar);
    let bit_index = raw_bracket.map(str::to_owned);

    for candidate in demangle_leaf_candidates(raw_base) {
        if let Some(signal) = module
            .signals
            .iter()
            .find(|s| s.sv_name == candidate || s.lucid_name == candidate)
        {
            return Some((signal, bit_index));
        }
    }
    None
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
                let bit = if after.starts_with('[') {
                    strip_brackets(after).1.map(str::to_owned)
                } else {
                    None
                };
                if best
                    .as_ref()
                    .is_none_or(|(prev, _)| signal.sv_name.len() > prev.sv_name.len())
                {
                    best = Some((signal, bit));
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

    // Strip Vivado / Synplify / Yosys suffixes iteratively.
    let mut current = raw_base.to_owned();
    for _ in 0..4 {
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

fn strip_one_tool_suffix(s: &str) -> String {
    // Strip trailing `_i_<digits>` (Vivado combinational cell suffix)
    if let Some(idx) = s.rfind("_i_")
        && s[idx + 3..].chars().all(|c| c.is_ascii_digit())
        && !s[idx + 3..].is_empty()
    {
        return s[..idx].to_owned();
    }
    // Strip trailing `_rep<digits>` or `_replica<digits>` (Vivado fanout replication)
    for marker in ["_replica", "_rep"] {
        if let Some(idx) = s.rfind(marker) {
            let tail = &s[idx + marker.len()..];
            if tail.is_empty() || tail.chars().all(|c| c.is_ascii_digit() || c == '_') {
                return s[..idx].to_owned();
            }
        }
    }
    // Strip trailing `_RN<alnum>` (Synplify net suffix)
    if let Some(idx) = s.rfind("_RN")
        && s[idx + 3..].len() >= 2
        && s[idx + 3..].chars().all(|c| c.is_ascii_alphanumeric())
    {
        return s[..idx].to_owned();
    }
    for suffix in [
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

#[cfg(test)]
mod tests {
    use lucid_sv::{InstanceName, ModuleName, NameMap, SignalName};

    use super::{NameMapResolver, apply_name_map_to_timing};
    use crate::timing_model::{ResolvedEndpointConfidence, TimingPath, TimingSummary};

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
                        },
                        SignalName {
                            lucid_name: "cnt.q".to_owned(),
                            sv_name: "D_cnt_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 50,
                            end: 53,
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
                        },
                        SignalName {
                            lucid_name: "res.q".to_owned(),
                            sv_name: "D_res_q".to_owned(),
                            kind: "DffQ".to_owned(),
                            start: 45,
                            end: 48,
                        },
                    ],
                    instances: Vec::new(),
                },
            ],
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
}
