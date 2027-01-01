use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};

use lucid_sv::{NameMap, SignalName};
use wellen::{
    Hierarchy, Scope, ScopeRef, Signal, SignalRef, SignalValueRef, TimescaleUnit, VarDirection,
    VarRef, VarType,
};

use crate::{
    block::push_dedup_transition,
    packed_bits::{BitState, EXPAND_NIBBLE_2BIT, PackedBits, packed_byte_len},
    signal::{Layout, LoadedWaveform, PortShape, ScopeStyle, SignalRole, WaveGroup, WaveSignal},
    transitions::{LazyWaveSource, WaveTransitions, WaveTransitionsData},
    value::{SignalValueKind, Transition, ValueRadix, mask_u64_width},
};

/// Options for loading and mapping a waveform file.
#[derive(Clone, Debug, Default)]
pub struct WaveformLoadOptions<'a> {
    pub style: ScopeStyle,
    pub target_module: Option<&'a str>,
    pub ports: &'a [PortShape],
    pub name_map: Option<&'a NameMap>,
    pub sim_time_ps_hint: u64,
}

pub(crate) const MAX_EXPANDED_ARRAY_ELEMS: u32 = 32;

/// Loads an FST or VCD waveform from disk and maps signals to Lucid names and structured layouts.
///
/// Only the initially expanded root signals are decoded up front (and immediately unloaded from
/// `wellen`); collapsed internal signals and submodules are decoded lazily on first access.
pub fn load_waveform(
    path: &Path,
    options: &WaveformLoadOptions<'_>,
) -> Result<LoadedWaveform, String> {
    // wellen::simple::read panics if opening the file fails, so check up front.
    if let Err(error) = std::fs::File::open(path) {
        return Err(format!("failed to read waveform: {error}"));
    }
    let mut wave =
        wellen::simple::read(path).map_err(|error| format!("failed to read waveform: {error}"))?;

    let timescale = wave.hierarchy().timescale();
    let time_table_ps: Arc<[u64]> = wave
        .time_table()
        .iter()
        .map(|&t| convert_to_ps(t, timescale))
        .collect::<Vec<_>>()
        .into();
    let table_end_ps = time_table_ps.last().copied().unwrap_or(0);
    let end_time_ps = table_end_ps.max(options.sim_time_ps_hint).max(1);

    let root_scope = select_root_scope(wave.hierarchy(), options.target_module)
        .ok_or_else(|| "waveform contains no signal scopes".to_owned())?;

    let name_lookup = options.name_map.map(build_name_lookup);

    // Only eagerly batch-load the root default-expanded signals; collapsed internal/submodule
    // signals stay unloaded in wellen's compressed store until expanded or queried.
    let eager_refs =
        collect_eager_root_signal_refs(wave.hierarchy(), root_scope, options, name_lookup.as_ref());
    if !eager_refs.is_empty() {
        wave.load_signals_multi_threaded(&eager_refs);
    }

    let source = Arc::new(LazyWaveSource::new_pending(Arc::clone(&time_table_ps)));

    let mut groups = build_root_groups(
        &wave,
        &source,
        root_scope,
        &time_table_ps,
        options,
        name_lookup.as_ref(),
    );
    // Release wellen's copies of eagerly decoded signals immediately so RAM is never doubled.
    if !eager_refs.is_empty() {
        wave.unload_signals(&eager_refs);
    }
    source.attach_wave(wave);

    if find_primary_clock(&groups).is_none() {
        promote_fallback_clock(&mut groups);
    }

    Ok(LoadedWaveform::from_groups(end_time_ps, groups))
}

pub(crate) fn convert_to_ps(raw: u64, timescale: Option<wellen::Timescale>) -> u64 {
    let Some(ts) = timescale else {
        return raw;
    };
    let raw = u128::from(raw);
    let factor = u128::from(ts.factor.max(1));
    let ps = match ts.unit {
        TimescaleUnit::PicoSeconds => raw.saturating_mul(factor),
        TimescaleUnit::NanoSeconds => raw.saturating_mul(factor).saturating_mul(1_000),
        TimescaleUnit::MicroSeconds => raw.saturating_mul(factor).saturating_mul(1_000_000),
        TimescaleUnit::MilliSeconds => raw.saturating_mul(factor).saturating_mul(1_000_000_000),
        TimescaleUnit::Seconds => raw.saturating_mul(factor).saturating_mul(1_000_000_000_000),
        TimescaleUnit::FemtoSeconds => raw.saturating_mul(factor) / 1_000,
        TimescaleUnit::AttoSeconds => raw.saturating_mul(factor) / 1_000_000,
        TimescaleUnit::ZeptoSeconds => raw.saturating_mul(factor) / 1_000_000_000,
        TimescaleUnit::Unknown => raw,
    };
    u64::try_from(ps).unwrap_or(u64::MAX)
}

/// Unwraps synthetic simulator wrapper scopes (`TOP`, `alchitry_sv_dump` -> `tb`) so Icarus and
/// Verilator present the exact same user module hierarchy.
fn select_root_scope(hierarchy: &Hierarchy, target_module: Option<&str>) -> Option<ScopeRef> {
    let top_scopes: Vec<ScopeRef> = hierarchy.scopes().collect();
    if top_scopes.is_empty() {
        return None;
    }

    // Prefer a scope that matches target_module directly (ignoring `glbl` / `alchitry_sv_dump`).
    if let Some(target) = target_module {
        for &scope_ref in &top_scopes {
            let scope = &hierarchy[scope_ref];
            let name = scope.name(hierarchy);
            if name == target {
                return Some(unwrap_synthetic_scope(hierarchy, scope_ref, target_module));
            }
        }
    }

    // Pick first non-helper top scope (skip `glbl` if there's another module).
    let chosen = top_scopes
        .iter()
        .copied()
        .find(|&scope_ref| {
            let name = hierarchy[scope_ref].name(hierarchy);
            name != "glbl" && name != "$unit"
        })
        .unwrap_or(top_scopes[0]);

    Some(unwrap_synthetic_scope(hierarchy, chosen, target_module))
}

/// Synthetic top-level module name emitted by `alchitry_sim` when wrapping SystemVerilog
/// testbenches for waveform dumping or extra top-levels (e.g., Xilinx `glbl`).
pub const SV_DUMP_WRAPPER_MODULE: &str = "alchitry_sv_dump";

/// Instance name of the user's SystemVerilog testbench inside [`SV_DUMP_WRAPPER_MODULE`].
pub const SV_DUMP_WRAPPER_INSTANCE: &str = "tb";

fn unwrap_synthetic_scope(
    hierarchy: &Hierarchy,
    mut scope_ref: ScopeRef,
    target_module: Option<&str>,
) -> ScopeRef {
    for _ in 0..4 {
        let scope = &hierarchy[scope_ref];
        let name = scope.name(hierarchy);
        let children: Vec<ScopeRef> = scope.scopes(hierarchy).collect();
        if name == "TOP" {
            let non_helper: Vec<ScopeRef> = children
                .iter()
                .copied()
                .filter(|&child| {
                    let child_name = hierarchy[child].name(hierarchy);
                    child_name != "glbl" && child_name != "$unit"
                })
                .collect();
            if let Some(target) = target_module
                && let Some(&matched) = non_helper
                    .iter()
                    .find(|&&child| hierarchy[child].name(hierarchy) == target)
            {
                scope_ref = matched;
                continue;
            }
            if non_helper.len() == 1 {
                scope_ref = non_helper[0];
                continue;
            }
        }
        if name == SV_DUMP_WRAPPER_MODULE
            && let Some(tb) = children
                .iter()
                .copied()
                .find(|&child| hierarchy[child].name(hierarchy) == SV_DUMP_WRAPPER_INSTANCE)
                .or_else(|| children.first().copied())
        {
            scope_ref = tb;
            continue;
        }
        break;
    }
    scope_ref
}

fn collect_eager_root_signal_refs(
    hierarchy: &Hierarchy,
    root_scope_ref: ScopeRef,
    options: &WaveformLoadOptions<'_>,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> Vec<SignalRef> {
    let root_scope = &hierarchy[root_scope_ref];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push_var = |var_ref: VarRef| {
        let sig_ref = hierarchy[var_ref].signal_ref();
        if seen.insert(sig_ref) {
            out.push(sig_ref);
        }
    };

    if options.style == ScopeStyle::Dut && !options.ports.is_empty() {
        let mut var_by_name: HashMap<&str, VarRef> = HashMap::new();
        for var_ref in root_scope.vars(hierarchy) {
            let name = hierarchy[var_ref].name(hierarchy);
            if !is_internal_simulator_var(name) {
                var_by_name.entry(name).or_insert(var_ref);
            }
        }
        for port in options.ports {
            if let Some(&var_ref) = var_by_name
                .get(port.sv_name.as_str())
                .or_else(|| var_by_name.get(port.lucid_name.as_str()))
            {
                push_var(var_ref);
            }
        }
        return out;
    }

    // Testbench / Flat mode: root scope signals are expanded by default.
    let module_lookup = name_lookup.and_then(|lookup| lookup.for_scope(hierarchy, root_scope));
    for var_ref in root_scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        push_var(var_ref);
    }
    if let Some(lookup) = module_lookup
        && lookup.is_hls
    {
        for child_ref in root_scope.scopes(hierarchy) {
            let child = &hierarchy[child_ref];
            let is_core = child.name(hierarchy) == "u_core"
                || child
                    .component(hierarchy)
                    .is_some_and(|c| c.ends_with("__core"));
            if !is_core {
                continue;
            }
            for var_ref in child.vars(hierarchy) {
                let sv_name = hierarchy[var_ref].name(hierarchy);
                if lookup
                    .by_sv_name
                    .get(sv_name)
                    .is_some_and(|mapped| mapped.kind == "Var")
                {
                    push_var(var_ref);
                }
            }
        }
    }
    let parent_is_hls = module_lookup.is_some_and(|l| l.is_hls);
    if options.style == ScopeStyle::Testbench
        && !options.ports.is_empty()
        && let Some(dut_scope_ref) = select_testbench_dut_scope(
            hierarchy,
            root_scope,
            parent_is_hls,
            name_lookup,
            options.ports,
        )
    {
        let dut_scope = &hierarchy[dut_scope_ref];
        let mut var_by_name: HashMap<&str, VarRef> = HashMap::new();
        for var_ref in dut_scope.vars(hierarchy) {
            let name = hierarchy[var_ref].name(hierarchy);
            if !is_internal_simulator_var(name) {
                var_by_name.entry(name).or_insert(var_ref);
            }
        }
        for port in options.ports {
            if let Some(&var_ref) = var_by_name
                .get(port.sv_name.as_str())
                .or_else(|| var_by_name.get(port.lucid_name.as_str()))
            {
                push_var(var_ref);
            }
        }
    }
    out
}

#[inline]
fn var_type_is_bit_vector(var_type: VarType) -> bool {
    !matches!(
        var_type,
        VarType::Real
            | VarType::RealTime
            | VarType::RealParameter
            | VarType::ShortReal
            | VarType::String
    )
}

#[inline]
pub(crate) fn looks_like_clock_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "clk" || lower == "clock" || lower.ends_with("_clk") || lower.starts_with("clk_")
}

fn promote_fallback_clock(groups: &mut [WaveGroup]) -> bool {
    for group in groups.iter_mut() {
        for sig in &mut group.signals {
            if sig.bits == 1
                && looks_like_clock_name(&sig.name)
                && is_clock_signal(&sig.name, &sig.transitions)
            {
                sig.is_clock = true;
                sig.role = SignalRole::Clock;
                return true;
            }
        }
    }
    for group in groups.iter_mut() {
        if promote_fallback_clock(&mut group.subgroups) {
            return true;
        }
    }
    false
}

fn is_internal_simulator_var(name: &str) -> bool {
    name.starts_with("__V") || name.starts_with("_MP_")
}

/// Returns true for compiler-synthesized HLS / Calyx internal nets and pipeline
/// stage registers that should stay hidden unless explicitly mapped to a user
/// Lucid `var` or port in `NameMap`.
fn is_internal_hls_var(name: &str) -> bool {
    name.starts_with("_c_")
        || name.starts_with("_hls_")
        || name.starts_with("_skid_")
        || name.starts_with("_main_")
        || name.starts_with("_pipe_")
        || name.starts_with("_valid")
        || name.starts_with("_core_")
        || name.starts_with("_bo")
        || name.starts_with("_uo")
        || name.starts_with("_mux")
        || name.starts_with("_in_")
        || name.starts_with("_out_")
        || name.starts_with("_v_")
        || is_pipeline_stage_wire(name)
}

fn is_pipeline_stage_wire(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("_s") else {
        return false;
    };
    let Some((digits, _)) = rest.split_once('_') else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_internal_calyx_primitive_component(component: &str) -> bool {
    component.starts_with("std_")
        || component.starts_with("seq_mem_")
        || component.starts_with("alchitry_pipe_")
        || component == "undef"
}

struct ModuleNameLookup<'a> {
    lucid_module: &'a str,
    sv_module: &'a str,
    is_hls: bool,
    by_sv_name: HashMap<&'a str, &'a SignalName>,
}

struct DesignNameLookup<'a> {
    by_module: HashMap<&'a str, ModuleNameLookup<'a>>,
}

fn build_name_lookup(name_map: &NameMap) -> DesignNameLookup<'_> {
    let mut by_module = HashMap::new();
    for module in &name_map.modules {
        let mut by_sv_name = HashMap::new();
        let mut is_hls = false;
        let mut has_start = false;
        let mut has_done = false;
        let mut has_busy = false;
        let mut has_in_valid = false;
        let mut has_out_valid = false;
        for signal in &module.signals {
            if signal.kind == "Var" || signal.sv_name.starts_with("_c_") {
                is_hls = true;
            }
            match signal.lucid_name.as_str() {
                "start" => has_start = true,
                "done" => has_done = true,
                "busy" => has_busy = true,
                "in_valid" => has_in_valid = true,
                "out_valid" => has_out_valid = true,
                _ => {}
            }
            by_sv_name.insert(signal.sv_name.as_str(), signal);
        }
        if (has_start && has_done && has_busy) || (has_in_valid && has_out_valid) {
            is_hls = true;
        }
        let lookup = ModuleNameLookup {
            lucid_module: module.lucid_module.as_str(),
            sv_module: module.sv_module.as_str(),
            is_hls,
            by_sv_name,
        };
        by_module.insert(module.sv_module.as_str(), lookup);
    }
    for module in &name_map.sv_modules {
        if by_module.contains_key(module.sv_module.as_str()) {
            continue;
        }
        let mut by_sv_name = HashMap::new();
        for signal in &module.signals {
            by_sv_name.insert(signal.sv_name.as_str(), signal);
        }
        let lookup = ModuleNameLookup {
            lucid_module: module.lucid_module.as_str(),
            sv_module: module.sv_module.as_str(),
            is_hls: false,
            by_sv_name,
        };
        by_module.insert(module.sv_module.as_str(), lookup);
    }
    DesignNameLookup { by_module }
}

impl<'a> DesignNameLookup<'a> {
    fn for_scope(&self, hierarchy: &Hierarchy, scope: &Scope) -> Option<&ModuleNameLookup<'a>> {
        if let Some(component) = scope.component(hierarchy)
            && let Some(found) = self.by_module.get(component)
        {
            return Some(found);
        }
        let name = scope.name(hierarchy);
        if let Some(found) = self.by_module.get(name) {
            return Some(found);
        }
        // VCD files omit module type names (`scope.component()` is None) and only
        // record instance names (e.g. `u_gcd` for `gcd__WIDTH_16`). Match such
        // scopes by verifying that mapped SV signals of a known module are
        // present in this scope (or in its synthetic `u_core` child for pipelines).
        if scope.component(hierarchy).is_none() {
            let scope_vars: HashSet<&str> = scope
                .vars(hierarchy)
                .map(|v| hierarchy[v].name(hierarchy))
                .collect();
            if scope_vars.is_empty() {
                return None;
            }
            let core_vars: HashSet<&str> = scope
                .scopes(hierarchy)
                .filter(|&child_ref| hierarchy[child_ref].name(hierarchy) == "u_core")
                .flat_map(|child_ref| hierarchy[child_ref].vars(hierarchy))
                .map(|v| hierarchy[v].name(hierarchy))
                .collect();
            let mut best: Option<((bool, usize), &ModuleNameLookup<'a>)> = None;
            for lookup in self.by_module.values() {
                if lookup.by_sv_name.is_empty() {
                    continue;
                }
                let mut direct_total = 0usize;
                let mut matched = 0usize;
                let mut distinctive = false;
                for sig in lookup.by_sv_name.values() {
                    // Signals declared inside nested `generate` blocks live in child VCD scopes,
                    // not directly under this module's `scope_vars`.
                    if sig.sv_name.contains('.') {
                        continue;
                    }
                    direct_total += 1;
                    let present = scope_vars.contains(sig.sv_name.as_str())
                        || (sig.kind == "Var" && core_vars.contains(sig.sv_name.as_str()));
                    if present {
                        matched += 1;
                        if sig.kind == "Var"
                            || sig.sv_name.starts_with("_c_")
                            || sig.sv_name.starts_with("D_")
                            || !matches!(sig.lucid_name.as_str(), "clk" | "rst" | "in" | "out")
                        {
                            distinctive = true;
                        }
                    }
                }
                if direct_total == 0 || matched == 0 || !distinctive {
                    continue;
                }
                // Small modules require every direct signal to match (preventing tiny primitives
                // like `std_reg` from false-matching user modules). Larger modules allow strong
                // majority coverage (>= 3 matched and >= 60%) so SV modules still resolve when a
                // simulator optimizes away an unused wire or omits a local variable from VCD.
                let exact = matched == direct_total;
                let matches_scope = if direct_total <= 3 {
                    exact
                } else {
                    exact || (matched >= 3 && matched * 5 >= direct_total * 3)
                };
                let score = (exact, matched);
                if matches_scope && best.is_none_or(|(best_score, _)| score > best_score) {
                    best = Some((score, lookup));
                }
            }
            return best.map(|(_, lookup)| lookup);
        }
        None
    }

    fn display_scope_name<'b>(
        &self,
        raw_name: &'b str,
        module_lookup: Option<&ModuleNameLookup<'a>>,
    ) -> &'b str
    where
        'a: 'b,
    {
        if let Some(lookup) = module_lookup
            && raw_name == lookup.sv_module
        {
            return lookup.lucid_module;
        }
        if let Some(lookup) = self.by_module.get(raw_name) {
            return lookup.lucid_module;
        }
        raw_name
    }
}

fn build_root_groups(
    wave: &wellen::simple::Waveform,
    lazy_source: &Arc<LazyWaveSource>,
    root_scope_ref: ScopeRef,
    time_table_ps: &[u64],
    options: &WaveformLoadOptions<'_>,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> Vec<WaveGroup> {
    let hierarchy = wave.hierarchy();
    let root_scope = &hierarchy[root_scope_ref];
    let raw_root_name = root_scope.name(hierarchy);
    let module_lookup = name_lookup.and_then(|lookup| {
        options
            .target_module
            .and_then(|m| lookup.by_module.get(m))
            .or_else(|| lookup.for_scope(hierarchy, root_scope))
    });
    let root_name = name_lookup
        .map(|lookup| lookup.display_scope_name(raw_root_name, module_lookup))
        .unwrap_or(raw_root_name)
        .to_owned();

    // Map var names in the root scope for fast lookup.
    let mut root_vars: Vec<VarRef> = Vec::new();
    let mut var_by_name: HashMap<String, VarRef> = HashMap::new();
    let mut seen_var_names: HashSet<String> = HashSet::new();
    for var_ref in root_scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        if seen_var_names.insert(name.to_owned()) {
            var_by_name.insert(name.to_owned(), var_ref);
            root_vars.push(var_ref);
        }
    }

    let mut groups = Vec::new();
    let mut consumed_vars: HashSet<VarRef> = HashSet::new();

    if options.style == ScopeStyle::Dut && !options.ports.is_empty() {
        let mut port_signals = Vec::new();
        for port in options.ports {
            let var_ref = var_by_name
                .get(&port.sv_name)
                .or_else(|| var_by_name.get(&port.lucid_name))
                .copied();
            let Some(var_ref) = var_ref else {
                continue;
            };
            consumed_vars.insert(var_ref);
            let var = &hierarchy[var_ref];
            let transitions = decode_signal(wave, var.signal_ref(), port.bits, time_table_ps);
            let mut role = match port.direction.as_str() {
                "input" => SignalRole::Input,
                "output" => SignalRole::Output,
                "inout" => SignalRole::InOut,
                _ => SignalRole::Internal,
            };
            let is_clock = port.bits == 1 && is_clock_signal(&port.lucid_name, &transitions);
            if is_clock {
                role = SignalRole::Clock;
            }
            let default_radix = default_radix_for(port.bits, port.signed);
            let id = format!("ports/{}", port.lucid_name);
            let full_path = format!("{root_name}.{}", port.lucid_name);
            let children = expand_layout_children(
                &id,
                &full_path,
                &port.lucid_name,
                &port.layout,
                0,
                port.bits,
                port.signed,
                role,
                &transitions,
            );
            port_signals.push(WaveSignal {
                id,
                name: port.lucid_name.clone(),
                full_path,
                bits: port.bits,
                signed: port.signed,
                role,
                is_clock,
                default_radix,
                transitions,
                children,
            });
        }

        groups.push(WaveGroup {
            id: "ports".to_owned(),
            label: "Ports".to_owned(),
            default_expanded: true,
            signals: port_signals,
            subgroups: Vec::new(),
        });

        let mut internal_signals = build_scope_signals(
            wave,
            Some(lazy_source),
            &root_vars,
            &consumed_vars,
            &root_name,
            "internal",
            time_table_ps,
            module_lookup,
            true,
        );
        if module_lookup.is_some_and(|l| l.is_hls) {
            append_hls_core_vars(
                wave,
                Some(lazy_source),
                root_scope,
                &root_name,
                "internal",
                time_table_ps,
                module_lookup,
                &mut internal_signals,
            );
        }
        if !internal_signals.is_empty() {
            groups.push(WaveGroup {
                id: "internal".to_owned(),
                label: "Internal (DFF / Sig)".to_owned(),
                default_expanded: false,
                signals: internal_signals,
                subgroups: Vec::new(),
            });
        }
    } else {
        // SystemVerilog testbench (or Python without PortShapes): show top-level signals expanded.
        let mut top_signals = build_scope_signals(
            wave,
            None,
            &root_vars,
            &consumed_vars,
            &root_name,
            "top",
            time_table_ps,
            module_lookup,
            false,
        );
        if module_lookup.is_some_and(|l| l.is_hls) {
            append_hls_core_vars(
                wave,
                None,
                root_scope,
                &root_name,
                "top",
                time_table_ps,
                module_lookup,
                &mut top_signals,
            );
        }
        let top_label = if options.style == ScopeStyle::Testbench {
            format!("Testbench ({root_name})")
        } else {
            format!("Signals ({root_name})")
        };
        groups.push(WaveGroup {
            id: "top".to_owned(),
            label: top_label,
            default_expanded: true,
            signals: top_signals,
            subgroups: Vec::new(),
        });
    }

    // Submodules under root scope (collapsed by default -> decoded lazily on first access,
    // except a matched SV testbench DUT's Ports subgroup which is expanded and eagerly loaded).
    let parent_is_hls = module_lookup.is_some_and(|l| l.is_hls);
    let dut_scope_for_ports = if options.style == ScopeStyle::Testbench && !options.ports.is_empty()
    {
        select_testbench_dut_scope(
            hierarchy,
            root_scope,
            parent_is_hls,
            name_lookup,
            options.ports,
        )
    } else {
        None
    };

    let mut submodules = Vec::new();
    for child_scope_ref in root_scope.scopes(hierarchy) {
        if should_skip_hls_child_scope(hierarchy, child_scope_ref, parent_is_hls, name_lookup) {
            continue;
        }
        let child_ports = (dut_scope_for_ports == Some(child_scope_ref)).then_some(options.ports);
        let child_group = build_submodule_group(
            wave,
            lazy_source,
            child_scope_ref,
            &root_name,
            "sub",
            time_table_ps,
            name_lookup,
            child_ports,
        );
        if !group_is_empty(&child_group) {
            submodules.push((child_scope_ref, child_group));
        }
    }
    if !submodules.is_empty() {
        // For SV testbenches that have a single DUT child and few top signals, show the DUT group
        // right at top level (collapsed unless top has no signals or ports were matched) for clean navigation.
        if options.style == ScopeStyle::Testbench {
            let expand_first = groups.first().is_none_or(|g| g.signals.is_empty());
            for (idx, (scope_ref, mut sub)) in submodules.into_iter().enumerate() {
                if (idx == 0 && expand_first) || dut_scope_for_ports == Some(scope_ref) {
                    sub.default_expanded = true;
                }
                groups.push(sub);
            }
        } else {
            groups.push(WaveGroup {
                id: "submodules".to_owned(),
                label: "Submodules".to_owned(),
                default_expanded: false,
                signals: Vec::new(),
                subgroups: submodules.into_iter().map(|(_, g)| g).collect(),
            });
        }
    }

    groups
}

fn select_testbench_dut_scope(
    hierarchy: &Hierarchy,
    root_scope: &Scope,
    parent_is_hls: bool,
    name_lookup: Option<&DesignNameLookup<'_>>,
    ports: &[PortShape],
) -> Option<ScopeRef> {
    let mut best: Option<(ScopeRef, usize)> = None;
    for child_scope_ref in root_scope.scopes(hierarchy) {
        if should_skip_hls_child_scope(hierarchy, child_scope_ref, parent_is_hls, name_lookup) {
            continue;
        }
        let child = &hierarchy[child_scope_ref];
        let var_names: HashSet<&str> = child
            .vars(hierarchy)
            .map(|v| hierarchy[v].name(hierarchy))
            .collect();
        let matched = ports
            .iter()
            .filter(|port| {
                var_names.contains(port.sv_name.as_str())
                    || var_names.contains(port.lucid_name.as_str())
            })
            .count();
        if matched > 0 && best.is_none_or(|(_, best_count)| matched > best_count) {
            best = Some((child_scope_ref, matched));
        }
    }
    best.map(|(scope, _)| scope)
}

fn should_skip_hls_child_scope(
    hierarchy: &Hierarchy,
    child_scope_ref: ScopeRef,
    parent_is_hls: bool,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> bool {
    let child = &hierarchy[child_scope_ref];
    let child_name = child.name(hierarchy);
    if let Some(component) = child.component(hierarchy)
        && is_internal_calyx_primitive_component(component)
    {
        return true;
    }
    if !parent_is_hls {
        return false;
    }
    // Synthetic Calyx pipeline core wrapper (`u_core`) is flattened into its parent scope.
    if child_name == "u_core"
        || child
            .component(hierarchy)
            .is_some_and(|c| c.ends_with("__core"))
    {
        return true;
    }
    // Inside an HLS module, only expose child scopes that correspond to real
    // user-declared sub-HLS modules present in `NameMap` (hiding internal
    // `std_reg`, `std_add`, `fsm`, `V_*` primitive cells).
    name_lookup.is_some_and(|lookup| lookup.for_scope(hierarchy, child).is_none())
}

/// Promotes mapped user `var` signals from a Calyx-backed `hls pipeline`'s
/// synthetic `u_core` child scope directly into the parent pipeline's signal
/// list so users see their `var`s cleanly without an extra `u_core` wrapper level.
#[allow(clippy::too_many_arguments)]
fn append_hls_core_vars(
    wave: &wellen::simple::Waveform,
    lazy_source: Option<&Arc<LazyWaveSource>>,
    parent_scope: &Scope,
    scope_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    module_lookup: Option<&ModuleNameLookup<'_>>,
    out: &mut Vec<WaveSignal>,
) {
    let Some(lookup) = module_lookup else {
        return;
    };
    let hierarchy = wave.hierarchy();
    let existing_names: HashSet<String> = out.iter().map(|s| s.name.clone()).collect();
    for child_ref in parent_scope.scopes(hierarchy) {
        let child = &hierarchy[child_ref];
        let is_core = child.name(hierarchy) == "u_core"
            || child
                .component(hierarchy)
                .is_some_and(|c| c.ends_with("__core"));
        if !is_core {
            continue;
        }
        let mut core_vars = Vec::new();
        for var_ref in child.vars(hierarchy) {
            let sv_name = hierarchy[var_ref].name(hierarchy);
            if let Some(mapped) = lookup.by_sv_name.get(sv_name).copied()
                && mapped.kind == "Var"
                && !existing_names.contains(&mapped.lucid_name)
            {
                core_vars.push(var_ref);
            }
        }
        if !core_vars.is_empty() {
            let empty = HashSet::new();
            out.extend(build_scope_signals(
                wave,
                lazy_source,
                &core_vars,
                &empty,
                scope_path,
                id_prefix,
                time_table_ps,
                Some(lookup),
                false,
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_submodule_group(
    wave: &wellen::simple::Waveform,
    lazy_source: &Arc<LazyWaveSource>,
    scope_ref: ScopeRef,
    parent_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    name_lookup: Option<&DesignNameLookup<'_>>,
    dut_ports: Option<&[PortShape]>,
) -> WaveGroup {
    let hierarchy = wave.hierarchy();
    let scope = &hierarchy[scope_ref];
    let raw_scope_name = scope.name(hierarchy);
    let module_lookup = name_lookup.and_then(|lookup| lookup.for_scope(hierarchy, scope));
    let scope_name = name_lookup
        .map(|lookup| lookup.display_scope_name(raw_scope_name, module_lookup))
        .unwrap_or(raw_scope_name);
    let full_scope_path = format!("{parent_path}.{scope_name}");
    let group_id = format!("{id_prefix}/{scope_name}");

    let mut vars = Vec::new();
    let mut var_by_name: HashMap<String, VarRef> = HashMap::new();
    let mut seen_names = HashSet::new();
    for var_ref in scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        if seen_names.insert(name.to_owned()) {
            var_by_name.insert(name.to_owned(), var_ref);
            vars.push(var_ref);
        }
    }

    let is_hls = module_lookup.is_some_and(|l| l.is_hls);
    let mut signals = Vec::new();
    let mut subgroups = Vec::new();

    if let Some(ports) = dut_ports
        && !ports.is_empty()
    {
        let mut consumed = HashSet::new();
        let mut port_signals = Vec::new();
        for port in ports {
            let var_ref = var_by_name
                .get(&port.sv_name)
                .or_else(|| var_by_name.get(&port.lucid_name))
                .copied();
            let Some(var_ref) = var_ref else {
                continue;
            };
            consumed.insert(var_ref);
            let var = &hierarchy[var_ref];
            let actual_bits = var.length(hierarchy).unwrap_or(port.bits).max(1);
            let transitions = decode_signal(wave, var.signal_ref(), actual_bits, time_table_ps);
            let mut role = match port.direction.as_str() {
                "input" => SignalRole::Input,
                "output" => SignalRole::Output,
                "inout" => SignalRole::InOut,
                _ => SignalRole::Internal,
            };
            let is_clock = actual_bits == 1 && is_clock_signal(&port.lucid_name, &transitions);
            if is_clock {
                role = SignalRole::Clock;
            }
            let default_radix = default_radix_for(actual_bits, port.signed);
            let id = format!("{group_id}/ports/{}", port.lucid_name);
            let full_path = format!("{full_scope_path}.{}", port.lucid_name);
            // Only expand struct/array layouts when the waveform's actual bit width matches
            // the default-parameter port layout (SV testbenches may override DUT parameters).
            let children = if actual_bits == port.bits {
                expand_layout_children(
                    &id,
                    &full_path,
                    &port.lucid_name,
                    &port.layout,
                    0,
                    port.bits,
                    port.signed,
                    role,
                    &transitions,
                )
            } else {
                Vec::new()
            };
            port_signals.push(WaveSignal {
                id,
                name: port.lucid_name.clone(),
                full_path,
                bits: actual_bits,
                signed: port.signed,
                role,
                is_clock,
                default_radix,
                transitions,
                children,
            });
        }
        if !port_signals.is_empty() {
            subgroups.push(WaveGroup {
                id: format!("{group_id}/ports"),
                label: "Ports".to_owned(),
                default_expanded: true,
                signals: port_signals,
                subgroups: Vec::new(),
            });
        }
        let mut internal_signals = build_scope_signals(
            wave,
            Some(lazy_source),
            &vars,
            &consumed,
            &full_scope_path,
            &format!("{group_id}/internal"),
            time_table_ps,
            module_lookup,
            true,
        );
        if is_hls {
            append_hls_core_vars(
                wave,
                Some(lazy_source),
                scope,
                &full_scope_path,
                &format!("{group_id}/internal"),
                time_table_ps,
                module_lookup,
                &mut internal_signals,
            );
        }
        if !internal_signals.is_empty() {
            subgroups.push(WaveGroup {
                id: format!("{group_id}/internal"),
                label: "Internal (DFF / Sig)".to_owned(),
                default_expanded: false,
                signals: internal_signals,
                subgroups: Vec::new(),
            });
        }
    } else {
        let empty = HashSet::new();
        signals = build_scope_signals(
            wave,
            Some(lazy_source),
            &vars,
            &empty,
            &full_scope_path,
            &group_id,
            time_table_ps,
            module_lookup,
            true,
        );
        if is_hls {
            append_hls_core_vars(
                wave,
                Some(lazy_source),
                scope,
                &full_scope_path,
                &group_id,
                time_table_ps,
                module_lookup,
                &mut signals,
            );
        }
    }

    for child in scope.scopes(hierarchy) {
        if should_skip_hls_child_scope(hierarchy, child, is_hls, name_lookup) {
            continue;
        }
        let sub = build_submodule_group(
            wave,
            lazy_source,
            child,
            &full_scope_path,
            &group_id,
            time_table_ps,
            name_lookup,
            None,
        );
        if !group_is_empty(&sub) {
            subgroups.push(sub);
        }
    }

    WaveGroup {
        id: group_id,
        label: scope_name.to_owned(),
        default_expanded: false,
        signals,
        subgroups,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_scope_signals(
    wave: &wellen::simple::Waveform,
    lazy_source: Option<&Arc<LazyWaveSource>>,
    vars: &[VarRef],
    consumed: &HashSet<VarRef>,
    scope_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    module_lookup: Option<&ModuleNameLookup<'_>>,
    pair_dffs: bool,
) -> Vec<WaveSignal> {
    let hierarchy = wave.hierarchy();
    let mut raw_signals = Vec::new();
    let is_hls_scope = module_lookup.is_some_and(|l| l.is_hls);

    for &var_ref in vars {
        if consumed.contains(&var_ref) {
            continue;
        }
        let var = &hierarchy[var_ref];
        let sv_name = var.name(hierarchy);
        let mapped = module_lookup.and_then(|lookup| lookup.by_sv_name.get(sv_name).copied());
        // Hide compiler-synthesized HLS / Calyx internal nets unless mapped in NameMap.
        if mapped.is_none() && (is_internal_hls_var(sv_name) || is_hls_scope) {
            continue;
        }
        let display_name = mapped
            .map(|sig| sig.lucid_name.clone())
            .unwrap_or_else(|| sv_name.to_owned());
        let bits = var.length(hierarchy).unwrap_or(1);
        let (transitions, is_clock) = if let Some(source) = lazy_source {
            let transitions = WaveTransitions::lazy(
                Arc::clone(source),
                var.signal_ref(),
                bits,
                var_type_is_bit_vector(var.var_type()),
                display_name.clone(),
            );
            (transitions, false)
        } else {
            let transitions = decode_signal(wave, var.signal_ref(), bits, time_table_ps);
            let is_clock = bits == 1 && is_clock_signal(&display_name, &transitions);
            (transitions, is_clock)
        };
        let role = if is_clock {
            SignalRole::Clock
        } else {
            role_from_var_and_map(var.direction(), mapped)
        };
        let signed =
            mapped.is_some_and(|sig| sig.signed) || var.var_type() == wellen::VarType::Integer;
        let default_radix = default_radix_for(bits, signed);

        raw_signals.push(WaveSignal {
            id: format!("{id_prefix}/{display_name}"),
            full_path: format!("{scope_path}.{display_name}"),
            name: display_name,
            bits,
            signed,
            role,
            is_clock,
            default_radix,
            transitions,
            children: Vec::new(),
        });
    }

    if !pair_dffs {
        return raw_signals;
    }

    // Tuck `<dff>.d` cleanly under `<dff>.q` so internal DFF lists stay half as noisy.
    let mut dff_d_by_base: HashMap<String, WaveSignal> = HashMap::new();
    let mut q_bases: HashSet<String> = HashSet::new();
    for sig in &raw_signals {
        if let Some(base) = sig.name.strip_suffix(".q") {
            q_bases.insert(base.to_owned());
        }
    }
    let mut kept = Vec::with_capacity(raw_signals.len());
    for sig in raw_signals {
        if let Some(base) = sig.name.strip_suffix(".d")
            && q_bases.contains(base)
        {
            dff_d_by_base.insert(base.to_owned(), sig);
            continue;
        }
        kept.push(sig);
    }
    for sig in &mut kept {
        if let Some(base) = sig.name.strip_suffix(".q")
            && let Some(d_sig) = dff_d_by_base.remove(base)
        {
            sig.children.push(d_sig);
        }
    }
    // Re-append any unpaired `.d` signals just in case.
    kept.extend(dff_d_by_base.into_values());
    kept
}

fn role_from_var_and_map(direction: VarDirection, mapped: Option<&SignalName>) -> SignalRole {
    if let Some(sig) = mapped {
        match sig.kind.as_str() {
            "Input" => return SignalRole::Input,
            "Output" => return SignalRole::Output,
            "InOut" => return SignalRole::InOut,
            _ => {}
        }
    }
    match direction {
        VarDirection::Input => SignalRole::Input,
        VarDirection::Output => SignalRole::Output,
        VarDirection::InOut => SignalRole::InOut,
        _ => SignalRole::Internal,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn expand_layout_children(
    parent_id: &str,
    parent_path: &str,
    parent_name: &str,
    layout: &Layout,
    base_lsb: u32,
    total_bits: u32,
    signed: bool,
    role: SignalRole,
    parent_transitions: &WaveTransitions,
) -> Vec<WaveSignal> {
    match layout {
        Layout::Bits => Vec::new(),
        Layout::Array { len, stride, elem } => {
            if *len == 0 || *len > MAX_EXPANDED_ARRAY_ELEMS || *stride == 0 {
                return Vec::new();
            }
            let mut children = Vec::with_capacity(*len as usize);
            for index in 0..*len {
                let Some(offset) = index.checked_mul(*stride) else {
                    break;
                };
                let Some(elem_lsb) = base_lsb.checked_add(offset) else {
                    break;
                };
                let elem_transitions =
                    slice_transitions(parent_transitions, total_bits, elem_lsb, *stride);
                let name = format!("{parent_name}[{index}]");
                let id = format!("{parent_id}/[{index}]");
                let full_path = format!("{parent_path}[{index}]");
                let elem_signed = signed && matches!(elem.as_ref(), Layout::Bits);
                let nested = expand_layout_children(
                    &id,
                    &full_path,
                    &name,
                    elem,
                    0,
                    *stride,
                    signed,
                    role,
                    &elem_transitions,
                );
                children.push(WaveSignal {
                    id,
                    name,
                    full_path,
                    bits: *stride,
                    signed: elem_signed,
                    role,
                    is_clock: false,
                    default_radix: default_radix_for(*stride, elem_signed),
                    transitions: elem_transitions,
                    children: nested,
                });
            }
            children
        }
        Layout::Struct { members } => {
            let mut children = Vec::with_capacity(members.len());
            for (member_name, m_lsb, m_bits, m_signed, m_layout) in members {
                if *m_bits == 0 {
                    continue;
                }
                let Some(abs_lsb) = base_lsb.checked_add(*m_lsb) else {
                    continue;
                };
                let member_transitions =
                    slice_transitions(parent_transitions, total_bits, abs_lsb, *m_bits);
                let id = format!("{parent_id}.{member_name}");
                let full_path = format!("{parent_path}.{member_name}");
                let nested = expand_layout_children(
                    &id,
                    &full_path,
                    member_name,
                    m_layout,
                    0,
                    *m_bits,
                    *m_signed,
                    role,
                    &member_transitions,
                );
                children.push(WaveSignal {
                    id,
                    name: member_name.clone(),
                    full_path,
                    bits: *m_bits,
                    signed: *m_signed,
                    role,
                    is_clock: false,
                    default_radix: default_radix_for(*m_bits, *m_signed),
                    transitions: member_transitions,
                    children: nested,
                });
            }
            children
        }
    }
}

pub(crate) fn slice_transitions(
    parent: &WaveTransitions,
    total_bits: u32,
    lsb: u32,
    width: u32,
) -> WaveTransitions {
    parent.slice_bits(total_bits, lsb, width)
}

fn decode_signal(
    wave: &wellen::simple::Waveform,
    signal_ref: SignalRef,
    bits: u32,
    time_table_ps: &[u64],
) -> WaveTransitions {
    let Some(signal) = wave.get_signal(signal_ref) else {
        return WaveTransitions::default();
    };
    decode_wellen_signal(signal, bits, time_table_ps)
}

fn decode_wellen_bitvec(bv: wellen::BitVecRef<'_>, bits: u32) -> SignalValueKind {
    let target_bits = bits.max(1);
    if target_bits == 1 {
        let bit = if bv.width() == 0 {
            BitState::Zero
        } else {
            BitState::from_char(bv.get_bit(0).as_ascii())
        };
        return SignalValueKind::Bit(bit);
    }
    if target_bits <= 64 {
        if let Some(bytes) = bv.be_bytes() {
            let mut val = 0u64;
            let start = bytes.len().saturating_sub(8);
            for &b in &bytes[start..] {
                val = (val << 8) | u64::from(b);
            }
            val &= mask_u64_width(target_bits as u8);
            return SignalValueKind::U64 {
                value: val,
                width: target_bits as u8,
            };
        }
        // Single pass packs 4-state bits inline while checking if the value is purely 2-state.
        let bv_w = bv.width().min(target_bits);
        let mut val = 0u64;
        let mut all_two_state = true;
        let mut inline_bytes = [0u8; 16];
        for bit_i in 0..bv_w {
            let bit = BitState::from_char(bv.get_bit(bit_i).as_ascii());
            inline_bytes[(bit_i as usize) >> 2] |= bit.code() << ((bit_i & 3) * 2);
            match bit {
                BitState::Zero => {}
                BitState::One => val |= 1u64 << bit_i,
                BitState::X | BitState::Z => all_two_state = false,
            }
        }
        return if all_two_state {
            SignalValueKind::U64 {
                value: val,
                width: target_bits as u8,
            }
        } else {
            SignalValueKind::Bits(PackedBits::from_inline(target_bits as u8, inline_bytes))
        };
    }

    let mut packed = vec![0u8; packed_byte_len(target_bits)];
    if let Some(be_bytes) = bv.be_bytes() {
        for (byte_idx, &b) in be_bytes.iter().rev().enumerate() {
            let dst_lo = byte_idx * 2;
            if dst_lo >= packed.len() {
                break;
            }
            packed[dst_lo] = EXPAND_NIBBLE_2BIT[(b & 0x0F) as usize];
            if dst_lo + 1 < packed.len() {
                packed[dst_lo + 1] = EXPAND_NIBBLE_2BIT[((b >> 4) & 0x0F) as usize];
            }
        }
    } else {
        let bv_w = bv.width().min(target_bits);
        for bit_i in 0..bv_w {
            let code = BitState::from_char(bv.get_bit(bit_i).as_ascii()).code();
            packed[(bit_i as usize) >> 2] |= code << ((bit_i & 3) * 2);
        }
    }
    SignalValueKind::Bits(PackedBits::from_packed_vec(target_bits, packed))
}

fn decode_wellen_signal(signal: &Signal, bits: u32, time_table_ps: &[u64]) -> WaveTransitions {
    WaveTransitions::from_data(decode_wellen_signal_data(signal, bits, time_table_ps))
}

pub(crate) fn decode_wellen_signal_data(
    signal: &Signal,
    bits: u32,
    time_table_ps: &[u64],
) -> WaveTransitionsData {
    let mut transitions: Vec<Transition> = Vec::new();
    for (time_idx, value_ref) in signal.iter_changes() {
        let Some(&time_ps) = time_table_ps.get(time_idx as usize) else {
            continue;
        };
        let value = match value_ref {
            SignalValueRef::BitVec(bv) => decode_wellen_bitvec(bv, bits),
            SignalValueRef::Real(r) => SignalValueKind::Real(r),
            SignalValueRef::String(s) => SignalValueKind::Text(s.into()),
            SignalValueRef::Event => SignalValueKind::Bit(BitState::One),
        };
        push_dedup_transition(&mut transitions, time_ps, value, None);
    }
    WaveTransitionsData::from_vec(transitions)
}

pub(crate) fn default_radix_for(bits: u32, signed: bool) -> ValueRadix {
    if signed {
        ValueRadix::SignedDec
    } else if bits <= 4 {
        ValueRadix::UnsignedDec
    } else {
        ValueRadix::Hex
    }
}

pub(crate) fn is_clock_signal(name: &str, transitions: &WaveTransitions) -> bool {
    if transitions.raw_view().len() < 4 {
        return false;
    }
    let looks_like_clk_name = looks_like_clock_name(name);

    let mut alternating_count = 0usize;
    let mut half_periods = Vec::new();
    let mut prev: Option<(u64, BitState)> = None;
    for t in transitions {
        let SignalValueKind::Bit(state) = t.value else {
            return false;
        };
        if !matches!(state, BitState::Zero | BitState::One) {
            continue;
        }
        if let Some((prev_t, prev_state)) = prev
            && prev_state != state
            && t.time_ps > prev_t
        {
            alternating_count += 1;
            half_periods.push(t.time_ps - prev_t);
            if looks_like_clk_name && alternating_count >= 3 {
                return true;
            }
        }
        prev = Some((t.time_ps, state));
    }

    if alternating_count < 3 {
        return false;
    }
    if looks_like_clk_name {
        return true;
    }
    // Require strong periodicity (at least 6 toggles and >=85% identical half-periods) for non-clk names.
    if half_periods.len() < 6 {
        return false;
    }
    let mut sorted = half_periods.clone();
    sorted.sort_unstable();
    let median = sorted[sorted.len() / 2];
    if median == 0 {
        return false;
    }
    let matching = half_periods.iter().filter(|&&dt| dt == median).count();
    matching * 100 >= half_periods.len() * 85
}

pub(crate) fn detect_clock_period_ps(transitions: &WaveTransitions) -> Option<u64> {
    let edges = extract_rising_edges(transitions);
    if edges.len() < 2 {
        return None;
    }
    let mut periods: Vec<u64> = edges
        .windows(2)
        .filter_map(|w| w[1].checked_sub(w[0]).filter(|&dt| dt > 0))
        .collect();
    if periods.is_empty() {
        return None;
    }
    periods.sort_unstable();
    Some(periods[periods.len() / 2])
}

pub(crate) fn extract_rising_edges(transitions: &WaveTransitions) -> Vec<u64> {
    let mut edges = Vec::new();
    let mut prev_state: Option<BitState> = None;
    for t in transitions {
        if let SignalValueKind::Bit(state) = t.value {
            if state == BitState::One && prev_state == Some(BitState::Zero) {
                edges.push(t.time_ps);
            }
            prev_state = Some(state);
        }
    }
    edges
}

pub(crate) fn find_primary_clock(groups: &[WaveGroup]) -> Option<&WaveSignal> {
    for group in groups {
        if let Some(sig) = group.signals.iter().find(|s| s.is_clock) {
            return Some(sig);
        }
    }
    for group in groups {
        if let Some(sig) = find_primary_clock(&group.subgroups) {
            return Some(sig);
        }
    }
    None
}

pub(crate) fn group_is_empty(group: &WaveGroup) -> bool {
    group.signals.is_empty() && group.subgroups.iter().all(group_is_empty)
}
