use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use lucid_sv::{NameMap, SignalName};
use num_bigint::{BigInt, BigUint, Sign};
use serde::{Deserialize, Serialize};
use wellen::{
    Hierarchy, Scope, ScopeRef, Signal, SignalRef, SignalValueRef, TimescaleUnit, VarDirection,
    VarRef,
};

/// Structural shape of a top-level or captured port, used to expand packed arrays and structs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortShape {
    pub lucid_name: String,
    pub sv_name: String,
    pub direction: String,
    pub signed: bool,
    pub bits: u32,
    pub layout: Layout,
}

/// Recursive bit-slice layout for packed arrays and structs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Layout {
    Bits,
    Array {
        len: u32,
        stride: u32,
        elem: Box<Layout>,
    },
    Struct {
        members: Vec<(String, u32, u32, bool, Layout)>,
    },
}

/// Controls how top-level scopes are grouped when loading a waveform trace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScopeStyle {
    /// Target DUT with structured `Ports` / `Internal` / `Submodules` groups.
    #[default]
    Dut,
    /// Top-level HDL testbench with top signals and direct child DUT groups.
    Testbench,
}

/// Semantic role of a waveform signal, used for grouping and subtle color coding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalRole {
    Input,
    Output,
    InOut,
    Internal,
    Clock,
}

/// Display format for multi-bit waveform signals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueRadix {
    Hex,
    UnsignedDec,
    SignedDec,
    Binary,
    Ascii,
    Analog,
}

impl ValueRadix {
    pub const ALL: &'static [Self] = &[
        Self::Hex,
        Self::UnsignedDec,
        Self::SignedDec,
        Self::Binary,
        Self::Ascii,
        Self::Analog,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hex => "Hex",
            Self::UnsignedDec => "Dec",
            Self::SignedDec => "Signed",
            Self::Binary => "Bin",
            Self::Ascii => "ASCII",
            Self::Analog => "Analog",
        }
    }
}

/// Single-bit 4-state logic level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitState {
    Zero,
    One,
    X,
    Z,
}

impl BitState {
    pub fn from_char(ch: char) -> Self {
        match ch {
            '0' | 'l' | 'L' => Self::Zero,
            '1' | 'h' | 'H' => Self::One,
            'z' | 'Z' => Self::Z,
            _ => Self::X,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Zero => "0",
            Self::One => "1",
            Self::X => "X",
            Self::Z => "Z",
        }
    }
}

/// Decoded value of a signal at a point in time.
#[derive(Clone, Debug, PartialEq)]
pub enum SignalValueKind {
    Bit(BitState),
    /// MSB-first lowercase bit string (`0`, `1`, `x`, `z`).
    Bits(String),
    Real(f64),
    Text(String),
}

impl SignalValueKind {
    pub fn has_x(&self) -> bool {
        match self {
            Self::Bit(BitState::X) => true,
            Self::Bits(bits) => bits.bytes().any(|b| !matches!(b, b'0' | b'1' | b'z')),
            _ => false,
        }
    }

    pub fn is_all_z(&self) -> bool {
        match self {
            Self::Bit(BitState::Z) => true,
            Self::Bits(bits) => !bits.is_empty() && bits.bytes().all(|b| b == b'z'),
            _ => false,
        }
    }

    pub fn has_z(&self) -> bool {
        match self {
            Self::Bit(BitState::Z) => true,
            Self::Bits(bits) => bits.bytes().any(|b| b == b'z'),
            _ => false,
        }
    }

    pub fn is_two_state(&self) -> bool {
        match self {
            Self::Bit(BitState::Zero | BitState::One) => true,
            Self::Bits(bits) => bits.bytes().all(|b| matches!(b, b'0' | b'1')),
            Self::Real(_) => true,
            _ => false,
        }
    }

    pub fn to_f64(&self, signed: bool) -> Option<f64> {
        match self {
            Self::Bit(BitState::Zero) => Some(0.0),
            Self::Bit(BitState::One) => Some(1.0),
            Self::Real(v) => Some(*v),
            Self::Bits(bits) => {
                if !bits.bytes().all(|b| matches!(b, b'0' | b'1')) || bits.is_empty() {
                    return None;
                }
                if signed {
                    let val = parse_signed_bigint(bits)?;
                    val.to_string().parse::<f64>().ok()
                } else {
                    let val = BigUint::parse_bytes(bits.as_bytes(), 2)?;
                    val.to_string().parse::<f64>().ok()
                }
            }
            _ => None,
        }
    }

    /// Formats this value cleanly for waveform capsules and the live value column.
    pub fn format(&self, radix: ValueRadix, signed: bool) -> String {
        match self {
            Self::Bit(bit) => bit.as_str().to_owned(),
            Self::Real(value) => format!("{value:.4}"),
            Self::Text(text) => text.clone(),
            Self::Bits(bits) => format_bits(bits, radix, signed),
        }
    }
}

/// One transition in a signal's timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct Transition {
    pub time_ps: u64,
    pub value: SignalValueKind,
}

/// One signal row (possibly with expandable array/struct/DFF children).
#[derive(Clone, Debug)]
pub struct WaveSignal {
    pub id: String,
    pub name: String,
    pub full_path: String,
    pub bits: u32,
    pub signed: bool,
    pub role: SignalRole,
    pub is_clock: bool,
    pub is_static: bool,
    pub default_radix: ValueRadix,
    pub transitions: Vec<Transition>,
    pub children: Vec<WaveSignal>,
}

impl WaveSignal {
    /// Returns the value active at `time_ps`, if any transition occurred at or before it.
    pub fn value_at(&self, time_ps: u64) -> Option<&SignalValueKind> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps <= time_ps);
        idx.checked_sub(1).map(|i| &self.transitions[i].value)
    }

    /// Returns the previous transition strictly before `time_ps`.
    pub fn prev_edge(&self, time_ps: u64) -> Option<u64> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps < time_ps);
        idx.checked_sub(1).map(|i| self.transitions[i].time_ps)
    }

    /// Returns the next transition strictly after `time_ps`.
    pub fn next_edge(&self, time_ps: u64) -> Option<u64> {
        let idx = self
            .transitions
            .partition_point(|transition| transition.time_ps <= time_ps);
        self.transitions.get(idx).map(|t| t.time_ps)
    }

    /// Returns `(min, max)` numeric range across all resolvable transitions (for Analog view).
    pub fn numeric_range(&self) -> Option<(f64, f64)> {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for transition in &self.transitions {
            if let Some(value) = transition.value.to_f64(self.signed)
                && value.is_finite()
            {
                min = min.min(value);
                max = max.max(value);
            }
        }
        if min.is_finite() && max.is_finite() {
            Some((min, max))
        } else {
            None
        }
    }
}

/// A collapsible group of signals (Ports, Internal, or a Submodule scope).
#[derive(Clone, Debug)]
pub struct WaveGroup {
    pub id: String,
    pub label: String,
    pub default_expanded: bool,
    pub signals: Vec<WaveSignal>,
    pub subgroups: Vec<WaveGroup>,
}

/// Parsed, Lucid-mapped waveform ready for GUI rendering (from simulation traces or hardware captures).
#[derive(Clone, Debug)]
pub struct LoadedWaveform {
    pub duration_ps: u64,
    pub clock_period_ps: Option<u64>,
    pub clock_rising_edges_ps: Vec<u64>,
    pub groups: Vec<WaveGroup>,
}

impl LoadedWaveform {
    /// Builds a [`LoadedWaveform`] directly from pre-populated signal groups
    /// (for example, live samples captured by an on-chip debugger).
    pub fn from_groups(duration_ps: u64, mut groups: Vec<WaveGroup>) -> Self {
        let mut clock_period_ps = None;
        let mut clock_rising_edges_ps = Vec::new();
        if let Some(primary) = find_primary_clock(&groups) {
            clock_period_ps = detect_clock_period_ps(&primary.transitions);
            clock_rising_edges_ps = extract_rising_edges(&primary.transitions);
        }
        groups.retain(|group| !group_is_empty(group));
        Self {
            duration_ps: duration_ps.max(1),
            clock_period_ps,
            clock_rising_edges_ps,
            groups,
        }
    }
}

/// Options for loading and mapping a waveform file.
#[derive(Clone, Debug, Default)]
pub struct WaveformLoadOptions<'a> {
    pub style: ScopeStyle,
    pub target_module: Option<&'a str>,
    pub ports: &'a [PortShape],
    pub name_map: Option<&'a NameMap>,
    pub sim_time_ps_hint: u64,
}

const MAX_EXPANDED_ARRAY_ELEMS: u32 = 32;

/// Loads an FST or VCD waveform from disk and maps signals to Lucid names and structured layouts.
pub fn load_waveform(
    path: &Path,
    options: &WaveformLoadOptions<'_>,
) -> Result<LoadedWaveform, String> {
    let mut wave =
        wellen::simple::read(path).map_err(|error| format!("failed to read waveform: {error}"))?;

    let timescale = wave.hierarchy().timescale();
    let time_table_ps: Vec<u64> = wave
        .time_table()
        .iter()
        .map(|&t| convert_to_ps(t, timescale))
        .collect();
    let table_end_ps = time_table_ps.last().copied().unwrap_or(0);
    let duration_ps = table_end_ps.max(options.sim_time_ps_hint).max(1);

    let root_scope = select_root_scope(wave.hierarchy(), options.target_module)
        .ok_or_else(|| "waveform contains no signal scopes".to_owned())?;

    // Collect all SignalRefs we actually need from the root scope tree and load them in one pass.
    let mut needed_refs = Vec::new();
    let mut seen_refs = HashSet::new();
    collect_scope_signal_refs(
        wave.hierarchy(),
        root_scope,
        &mut needed_refs,
        &mut seen_refs,
    );
    wave.load_signals_multi_threaded(&needed_refs);

    let name_lookup = options.name_map.map(build_name_lookup);

    let groups = build_root_groups(
        &wave,
        root_scope,
        &time_table_ps,
        options,
        name_lookup.as_ref(),
    );

    Ok(LoadedWaveform::from_groups(duration_ps, groups))
}

/// Formats a timestamp in picoseconds into concise, readable engineering units.
pub fn format_time_ps(ps: u64) -> String {
    if ps == 0 {
        return "0 ns".to_owned();
    }
    if ps < 1_000 {
        format!("{ps} ps")
    } else if ps < 1_000_000 {
        format_scaled(ps, 1_000, "ns")
    } else if ps < 1_000_000_000 {
        format_scaled(ps, 1_000_000, "µs")
    } else if ps < 1_000_000_000_000 {
        format_scaled(ps, 1_000_000_000, "ms")
    } else {
        format_scaled(ps, 1_000_000_000_000, "s")
    }
}

fn format_scaled(value: u64, divisor: u64, unit: &str) -> String {
    if value.is_multiple_of(divisor) {
        format!("{} {unit}", value / divisor)
    } else {
        let scaled = value as f64 / divisor as f64;
        let text = format!("{scaled:.3}");
        let trimmed = text.trim_end_matches('0').trim_end_matches('.');
        format!("{trimmed} {unit}")
    }
}

fn convert_to_ps(raw: u64, timescale: Option<wellen::Timescale>) -> u64 {
    let Some(ts) = timescale else {
        return raw;
    };
    let factor = u64::from(ts.factor.max(1));
    match ts.unit {
        TimescaleUnit::PicoSeconds => raw.saturating_mul(factor),
        TimescaleUnit::NanoSeconds => raw.saturating_mul(factor).saturating_mul(1_000),
        TimescaleUnit::MicroSeconds => raw.saturating_mul(factor).saturating_mul(1_000_000),
        TimescaleUnit::MilliSeconds => raw.saturating_mul(factor).saturating_mul(1_000_000_000),
        TimescaleUnit::Seconds => raw.saturating_mul(factor).saturating_mul(1_000_000_000_000),
        TimescaleUnit::FemtoSeconds => raw.saturating_mul(factor) / 1_000,
        TimescaleUnit::AttoSeconds => raw.saturating_mul(factor) / 1_000_000,
        TimescaleUnit::ZeptoSeconds => raw.saturating_mul(factor) / 1_000_000_000,
        TimescaleUnit::Unknown => raw,
    }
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
                return Some(unwrap_synthetic_scope(hierarchy, scope_ref));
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

    Some(unwrap_synthetic_scope(hierarchy, chosen))
}

fn unwrap_synthetic_scope(hierarchy: &Hierarchy, mut scope_ref: ScopeRef) -> ScopeRef {
    for _ in 0..4 {
        let scope = &hierarchy[scope_ref];
        let name = scope.name(hierarchy);
        let children: Vec<ScopeRef> = scope.scopes(hierarchy).collect();
        if name == "TOP" && children.len() == 1 {
            scope_ref = children[0];
            continue;
        }
        if name == "alchitry_sv_dump"
            && let Some(tb) = children
                .iter()
                .copied()
                .find(|&child| hierarchy[child].name(hierarchy) == "tb")
                .or_else(|| children.first().copied())
        {
            scope_ref = tb;
            continue;
        }
        break;
    }
    scope_ref
}

fn collect_scope_signal_refs(
    hierarchy: &Hierarchy,
    scope_ref: ScopeRef,
    out: &mut Vec<SignalRef>,
    seen: &mut HashSet<SignalRef>,
) {
    let scope = &hierarchy[scope_ref];
    for var_ref in scope.vars(hierarchy) {
        let var = &hierarchy[var_ref];
        if is_internal_simulator_var(var.name(hierarchy)) {
            continue;
        }
        let sig_ref = var.signal_ref();
        if seen.insert(sig_ref) {
            out.push(sig_ref);
        }
    }
    for child in scope.scopes(hierarchy) {
        collect_scope_signal_refs(hierarchy, child, out, seen);
    }
}

fn is_internal_simulator_var(name: &str) -> bool {
    name.starts_with("__V") || name.starts_with("_MP_")
}

struct ModuleNameLookup<'a> {
    by_sv_name: HashMap<&'a str, &'a SignalName>,
}

struct DesignNameLookup<'a> {
    by_module: HashMap<&'a str, ModuleNameLookup<'a>>,
}

fn build_name_lookup(name_map: &NameMap) -> DesignNameLookup<'_> {
    let mut by_module = HashMap::new();
    for module in &name_map.modules {
        let mut by_sv_name = HashMap::new();
        for signal in &module.signals {
            by_sv_name.insert(signal.sv_name.as_str(), signal);
        }
        let lookup = ModuleNameLookup { by_sv_name };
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
        self.by_module.get(name)
    }
}

fn build_root_groups(
    wave: &wellen::simple::Waveform,
    root_scope_ref: ScopeRef,
    time_table_ps: &[u64],
    options: &WaveformLoadOptions<'_>,
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> Vec<WaveGroup> {
    let hierarchy = wave.hierarchy();
    let root_scope = &hierarchy[root_scope_ref];
    let root_name = root_scope.name(hierarchy).to_owned();
    let module_lookup = name_lookup.and_then(|lookup| {
        options
            .target_module
            .and_then(|m| lookup.by_module.get(m))
            .or_else(|| lookup.for_scope(hierarchy, root_scope))
    });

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
            let is_static = transitions.len() <= 1;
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
                is_static,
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

        let internal_signals = build_scope_signals(
            wave,
            &root_vars,
            &consumed_vars,
            &root_name,
            "internal",
            time_table_ps,
            module_lookup,
            true,
        );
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
        let top_signals = build_scope_signals(
            wave,
            &root_vars,
            &consumed_vars,
            &root_name,
            "top",
            time_table_ps,
            module_lookup,
            false,
        );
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

    // Submodules under root scope.
    let mut submodules = Vec::new();
    for child_scope_ref in root_scope.scopes(hierarchy) {
        let child_group = build_submodule_group(
            wave,
            child_scope_ref,
            &root_name,
            "sub",
            time_table_ps,
            name_lookup,
        );
        if !group_is_empty(&child_group) {
            submodules.push(child_group);
        }
    }
    if !submodules.is_empty() {
        // For SV testbenches that have a single DUT child and few top signals, show the DUT group
        // right at top level (collapsed unless top has no signals) for super clean navigation.
        if options.style == ScopeStyle::Testbench {
            let expand_first = groups.first().is_none_or(|g| g.signals.is_empty());
            for (idx, mut sub) in submodules.into_iter().enumerate() {
                if idx == 0 && expand_first {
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
                subgroups: submodules,
            });
        }
    }

    groups
}

fn build_submodule_group(
    wave: &wellen::simple::Waveform,
    scope_ref: ScopeRef,
    parent_path: &str,
    id_prefix: &str,
    time_table_ps: &[u64],
    name_lookup: Option<&DesignNameLookup<'_>>,
) -> WaveGroup {
    let hierarchy = wave.hierarchy();
    let scope = &hierarchy[scope_ref];
    let scope_name = scope.name(hierarchy);
    let full_scope_path = format!("{parent_path}.{scope_name}");
    let group_id = format!("{id_prefix}/{scope_name}");
    let module_lookup = name_lookup.and_then(|lookup| lookup.for_scope(hierarchy, scope));

    let mut vars = Vec::new();
    let mut seen_names = HashSet::new();
    for var_ref in scope.vars(hierarchy) {
        let name = hierarchy[var_ref].name(hierarchy);
        if is_internal_simulator_var(name) {
            continue;
        }
        if seen_names.insert(name.to_owned()) {
            vars.push(var_ref);
        }
    }

    let empty = HashSet::new();
    let signals = build_scope_signals(
        wave,
        &vars,
        &empty,
        &full_scope_path,
        &group_id,
        time_table_ps,
        module_lookup,
        true,
    );

    let mut subgroups = Vec::new();
    for child in scope.scopes(hierarchy) {
        let sub = build_submodule_group(
            wave,
            child,
            &full_scope_path,
            &group_id,
            time_table_ps,
            name_lookup,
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

    for &var_ref in vars {
        if consumed.contains(&var_ref) {
            continue;
        }
        let var = &hierarchy[var_ref];
        let sv_name = var.name(hierarchy);
        let mapped = module_lookup.and_then(|lookup| lookup.by_sv_name.get(sv_name).copied());
        let display_name = mapped
            .map(|sig| sig.lucid_name.clone())
            .unwrap_or_else(|| sv_name.to_owned());
        let bits = var.length(hierarchy).unwrap_or(1);
        let transitions = decode_signal(wave, var.signal_ref(), bits, time_table_ps);
        let is_clock = bits == 1 && is_clock_signal(&display_name, &transitions);
        let role = if is_clock {
            SignalRole::Clock
        } else {
            role_from_var_and_map(var.direction(), mapped)
        };
        let is_static = transitions.len() <= 1;
        let signed = false;
        let default_radix = default_radix_for(bits, signed);

        raw_signals.push(WaveSignal {
            id: format!("{id_prefix}/{display_name}"),
            full_path: format!("{scope_path}.{display_name}"),
            name: display_name,
            bits,
            signed,
            role,
            is_clock,
            is_static,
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
fn expand_layout_children(
    parent_id: &str,
    parent_path: &str,
    parent_name: &str,
    layout: &Layout,
    base_lsb: u32,
    total_bits: u32,
    signed: bool,
    role: SignalRole,
    parent_transitions: &[Transition],
) -> Vec<WaveSignal> {
    match layout {
        Layout::Bits => Vec::new(),
        Layout::Array { len, stride, elem } => {
            if *len == 0 || *len > MAX_EXPANDED_ARRAY_ELEMS || *stride == 0 {
                return Vec::new();
            }
            let mut children = Vec::with_capacity(*len as usize);
            for index in 0..*len {
                let elem_lsb = base_lsb + index * stride;
                let elem_transitions =
                    slice_transitions(parent_transitions, total_bits, elem_lsb, *stride);
                let name = format!("{parent_name}[{index}]");
                let id = format!("{parent_id}/[{index}]");
                let full_path = format!("{parent_path}[{index}]");
                let is_static = elem_transitions.len() <= 1;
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
                    is_static,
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
                let abs_lsb = base_lsb + *m_lsb;
                let member_transitions =
                    slice_transitions(parent_transitions, total_bits, abs_lsb, *m_bits);
                let id = format!("{parent_id}.{member_name}");
                let full_path = format!("{parent_path}.{member_name}");
                let is_static = member_transitions.len() <= 1;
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
                    is_static,
                    default_radix: default_radix_for(*m_bits, *m_signed),
                    transitions: member_transitions,
                    children: nested,
                });
            }
            children
        }
    }
}

fn slice_transitions(
    parent: &[Transition],
    total_bits: u32,
    lsb: u32,
    width: u32,
) -> Vec<Transition> {
    let mut out: Vec<Transition> = Vec::new();
    let total = total_bits as usize;
    let width_usize = width as usize;
    let lsb_usize = lsb as usize;
    if width_usize == 0 || lsb_usize + width_usize > total {
        return out;
    }
    let start = total - lsb_usize - width_usize;
    let end = total - lsb_usize;

    for transition in parent {
        let sliced = match &transition.value {
            SignalValueKind::Bits(bits) => {
                let padded = normalize_bit_width(bits, total);
                let slice = &padded[start..end];
                if width == 1 {
                    SignalValueKind::Bit(BitState::from_char(slice.chars().next().unwrap_or('x')))
                } else {
                    SignalValueKind::Bits(slice.to_owned())
                }
            }
            SignalValueKind::Bit(bit) if width == 1 => SignalValueKind::Bit(*bit),
            _ => continue,
        };
        if out.last().is_some_and(|prev| prev.value == sliced) {
            continue;
        }
        out.push(Transition {
            time_ps: transition.time_ps,
            value: sliced,
        });
    }
    out
}

fn normalize_bit_width(bits: &str, width: usize) -> String {
    if bits.len() == width {
        bits.to_owned()
    } else if bits.len() < width {
        let pad = width - bits.len();
        let mut s = String::with_capacity(width);
        for _ in 0..pad {
            s.push('0');
        }
        s.push_str(bits);
        s
    } else {
        bits[bits.len() - width..].to_owned()
    }
}

fn decode_signal(
    wave: &wellen::simple::Waveform,
    signal_ref: SignalRef,
    bits: u32,
    time_table_ps: &[u64],
) -> Vec<Transition> {
    let Some(signal) = wave.get_signal(signal_ref) else {
        return Vec::new();
    };
    decode_wellen_signal(signal, bits, time_table_ps)
}

fn decode_wellen_signal(signal: &Signal, bits: u32, time_table_ps: &[u64]) -> Vec<Transition> {
    let mut transitions: Vec<Transition> = Vec::new();
    for (time_idx, value_ref) in signal.iter_changes() {
        let Some(&time_ps) = time_table_ps.get(time_idx as usize) else {
            continue;
        };
        let value = match value_ref {
            SignalValueRef::BitVec(bv) => {
                let raw = bv.bit_string().to_ascii_lowercase();
                if bits <= 1 && raw.len() == 1 {
                    SignalValueKind::Bit(BitState::from_char(raw.chars().next().unwrap_or('x')))
                } else {
                    SignalValueKind::Bits(normalize_bit_width(&raw, bits.max(1) as usize))
                }
            }
            SignalValueRef::Real(r) => SignalValueKind::Real(r),
            SignalValueRef::String(s) => SignalValueKind::Text(s.to_owned()),
            SignalValueRef::Event => SignalValueKind::Bit(BitState::One),
        };
        if let Some(last) = transitions.last_mut() {
            if last.time_ps == time_ps {
                // Keep final settled delta value at the same timestamp.
                last.value = value;
                continue;
            }
            if last.value == value {
                continue;
            }
        }
        transitions.push(Transition { time_ps, value });
    }
    transitions
}

fn default_radix_for(bits: u32, signed: bool) -> ValueRadix {
    if signed {
        ValueRadix::SignedDec
    } else if bits <= 4 {
        ValueRadix::UnsignedDec
    } else {
        ValueRadix::Hex
    }
}

fn is_clock_signal(name: &str, transitions: &[Transition]) -> bool {
    if transitions.len() < 4 {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    let looks_like_clk_name =
        lower == "clk" || lower == "clock" || lower.ends_with("_clk") || lower.starts_with("clk_");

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

fn detect_clock_period_ps(transitions: &[Transition]) -> Option<u64> {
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

fn extract_rising_edges(transitions: &[Transition]) -> Vec<u64> {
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

fn find_primary_clock(groups: &[WaveGroup]) -> Option<&WaveSignal> {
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

fn group_is_empty(group: &WaveGroup) -> bool {
    group.signals.is_empty() && group.subgroups.iter().all(group_is_empty)
}

fn parse_signed_bigint(bits: &str) -> Option<BigInt> {
    if bits.is_empty() || !bits.bytes().all(|b| matches!(b, b'0' | b'1')) {
        return None;
    }
    let unsigned = BigUint::parse_bytes(bits.as_bytes(), 2)?;
    if bits.starts_with('1') {
        let modulus = BigInt::from(1u8) << bits.len();
        Some(BigInt::from_biguint(Sign::Plus, unsigned) - modulus)
    } else {
        Some(BigInt::from_biguint(Sign::Plus, unsigned))
    }
}

fn format_bits(bits: &str, radix: ValueRadix, default_signed: bool) -> String {
    if bits.is_empty() {
        return String::new();
    }
    let all_zero_one = bits.bytes().all(|b| matches!(b, b'0' | b'1'));
    match radix {
        ValueRadix::Binary => format!("0b{bits}"),
        ValueRadix::Hex => format_hex(bits),
        ValueRadix::UnsignedDec => {
            if all_zero_one {
                BigUint::parse_bytes(bits.as_bytes(), 2)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format_hex(bits))
            } else {
                format_hex(bits)
            }
        }
        ValueRadix::SignedDec => {
            if all_zero_one {
                parse_signed_bigint(bits)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| format_hex(bits))
            } else {
                format_hex(bits)
            }
        }
        ValueRadix::Analog => {
            if all_zero_one {
                if default_signed {
                    parse_signed_bigint(bits)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| format_hex(bits))
                } else {
                    BigUint::parse_bytes(bits.as_bytes(), 2)
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| format_hex(bits))
                }
            } else {
                format_hex(bits)
            }
        }
        ValueRadix::Ascii => {
            if !all_zero_one || bits.len() < 8 {
                return format_hex(bits);
            }
            let padded_len = bits.len().div_ceil(8) * 8;
            let padded = normalize_bit_width(bits, padded_len);
            let mut text = String::new();
            for chunk in padded.as_bytes().chunks(8) {
                let s = std::str::from_utf8(chunk).unwrap_or("00000000");
                let byte = u8::from_str_radix(s, 2).unwrap_or(0);
                if byte.is_ascii_graphic() || byte == b' ' {
                    text.push(byte as char);
                } else {
                    text.push('.');
                }
            }
            format!("\"{text}\"")
        }
    }
}

fn format_hex(bits: &str) -> String {
    let nibble_count = bits.len().div_ceil(4);
    let pad = nibble_count * 4 - bits.len();
    let mut padded = String::with_capacity(nibble_count * 4);
    for _ in 0..pad {
        padded.push('0');
    }
    padded.push_str(bits);

    let mut out = String::with_capacity(nibble_count + 2);
    out.push_str("0x");
    for chunk in padded.as_bytes().chunks(4) {
        if chunk.iter().any(|&b| !matches!(b, b'0' | b'1' | b'z')) {
            out.push('X');
        } else if chunk.iter().all(|&b| b == b'z') {
            out.push('Z');
        } else if chunk.contains(&b'z') {
            out.push('z');
        } else {
            let mut val = 0u8;
            for &b in chunk {
                val = (val << 1) | u8::from(b == b'1');
            }
            let ch = match val {
                0..=9 => (b'0' + val) as char,
                _ => (b'A' + (val - 10)) as char,
            };
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn formats_time_units_cleanly() {
        assert_eq!(format_time_ps(0), "0 ns");
        assert_eq!(format_time_ps(500), "500 ps");
        assert_eq!(format_time_ps(10_000), "10 ns");
        assert_eq!(format_time_ps(12_500), "12.5 ns");
        assert_eq!(format_time_ps(1_250_000), "1.25 µs");
        assert_eq!(format_time_ps(2_000_000_000), "2 ms");
    }

    #[test]
    fn formats_values_across_radices_and_four_state() {
        let val = SignalValueKind::Bits("11111011".to_owned());
        assert_eq!(val.format(ValueRadix::Hex, false), "0xFB");
        assert_eq!(val.format(ValueRadix::UnsignedDec, false), "251");
        assert_eq!(val.format(ValueRadix::SignedDec, true), "-5");
        assert_eq!(val.format(ValueRadix::Binary, false), "0b11111011");

        let ascii = SignalValueKind::Bits("0100100001101001".to_owned());
        assert_eq!(ascii.format(ValueRadix::Ascii, false), "\"Hi\"");

        let unknown = SignalValueKind::Bits("0101xxxx".to_owned());
        assert!(unknown.has_x());
        assert_eq!(unknown.format(ValueRadix::Hex, false), "0x5X");

        let high_z = SignalValueKind::Bits("zzzzzzzz".to_owned());
        assert!(high_z.is_all_z());
        assert_eq!(high_z.format(ValueRadix::Hex, false), "0xZZ");
    }

    #[test]
    fn loads_vcd_maps_lucid_names_slices_arrays_and_detects_clock() {
        let dir = std::env::temp_dir().join(format!("alchitry-wave-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let vcd_path = dir.join("sample.vcd");
        fs::write(
            &vcd_path,
            r#"$timescale 1ns $end
$scope module TOP $end
$scope module counter $end
$var wire 1 ! clk $end
$var wire 1 " rst $end
$var wire 16 # grid $end
$var wire 4 $ D_ctr_q $end
$var wire 4 % D_ctr_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
1"
b0000000000000000 #
b0000 $
b0001 %
#5
1!
#10
0!
0"
b0000000100000010 #
b0001 $
b0010 %
#15
1!
#20
0!
b0000001100000100 #
b0010 $
b0011 %
#25
1!
#30
0!
"#,
        )
        .unwrap();

        let name_map = NameMap {
            modules: vec![lucid_sv::ModuleName {
                lucid_module: "counter".to_owned(),
                lucid_file: "counter.luc".to_owned(),
                sv_module: "counter".to_owned(),
                sv_file: "counter.sv".to_owned(),
                signals: vec![
                    SignalName {
                        lucid_name: "ctr.q".to_owned(),
                        sv_name: "D_ctr_q".to_owned(),
                        kind: "DffQ".to_owned(),
                        start: 0,
                        end: 5,
                    },
                    SignalName {
                        lucid_name: "ctr.d".to_owned(),
                        sv_name: "D_ctr_d".to_owned(),
                        kind: "DffD".to_owned(),
                        start: 6,
                        end: 11,
                    },
                ],
            }],
        };

        let ports = vec![
            PortShape {
                lucid_name: "clk".to_owned(),
                sv_name: "clk".to_owned(),
                direction: "input".to_owned(),
                signed: false,
                bits: 1,
                layout: Layout::Bits,
            },
            PortShape {
                lucid_name: "rst".to_owned(),
                sv_name: "rst".to_owned(),
                direction: "input".to_owned(),
                signed: false,
                bits: 1,
                layout: Layout::Bits,
            },
            PortShape {
                lucid_name: "grid".to_owned(),
                sv_name: "grid".to_owned(),
                direction: "output".to_owned(),
                signed: false,
                bits: 16,
                layout: Layout::Array {
                    len: 2,
                    stride: 8,
                    elem: Box::new(Layout::Bits),
                },
            },
        ];

        let loaded = load_waveform(
            &vcd_path,
            &WaveformLoadOptions {
                style: ScopeStyle::Dut,
                target_module: Some("counter"),
                ports: &ports,
                name_map: Some(&name_map),
                sim_time_ps_hint: 30_000,
            },
        )
        .unwrap();

        assert_eq!(loaded.duration_ps, 30_000);
        assert_eq!(loaded.clock_period_ps, Some(10_000));
        assert_eq!(loaded.clock_rising_edges_ps, vec![5_000, 15_000, 25_000]);

        let ports_group = &loaded.groups[0];
        assert_eq!(ports_group.label, "Ports");
        assert!(ports_group.default_expanded);
        assert_eq!(ports_group.signals.len(), 3);
        assert!(ports_group.signals[0].is_clock);
        assert_eq!(ports_group.signals[0].role, SignalRole::Clock);

        let grid = &ports_group.signals[2];
        assert_eq!(grid.children.len(), 2);
        assert_eq!(grid.children[0].name, "grid[0]");
        assert_eq!(grid.children[1].name, "grid[1]");
        assert_eq!(
            grid.children[0]
                .value_at(10_000)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0x02"
        );
        assert_eq!(
            grid.children[1]
                .value_at(10_000)
                .unwrap()
                .format(ValueRadix::Hex, false),
            "0x01"
        );

        let internal = &loaded.groups[1];
        assert_eq!(internal.label, "Internal (DFF / Sig)");
        assert!(!internal.default_expanded);
        assert_eq!(internal.signals.len(), 1);
        assert_eq!(internal.signals[0].name, "ctr.q");
        assert_eq!(internal.signals[0].children.len(), 1);
        assert_eq!(internal.signals[0].children[0].name, "ctr.d");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unwraps_verilator_sv_dump_wrapper_for_sv_benches() {
        let dir =
            std::env::temp_dir().join(format!("alchitry-sv-wave-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let vcd_path = dir.join("sv_tb.vcd");
        fs::write(
            &vcd_path,
            r#"$timescale 1ns $end
$scope module TOP $end
$scope module alchitry_sv_dump $end
$scope module tb $end
$var wire 1 ! clk $end
$var wire 1 " done $end
$scope module dut $end
$var wire 4 # D_ctr_q $end
$upscope $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
0"
b0000 #
#5
1!
#10
0!
1"
b0001 #
"#,
        )
        .unwrap();

        let loaded = load_waveform(
            &vcd_path,
            &WaveformLoadOptions {
                style: ScopeStyle::Testbench,
                target_module: Some("counter_tb"),
                ports: &[],
                name_map: None,
                sim_time_ps_hint: 10_000,
            },
        )
        .unwrap();

        assert_eq!(loaded.groups[0].label, "Testbench (tb)");
        assert_eq!(loaded.groups[0].signals.len(), 2);
        assert_eq!(loaded.groups[1].label, "dut");
        assert_eq!(loaded.groups[1].signals.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
