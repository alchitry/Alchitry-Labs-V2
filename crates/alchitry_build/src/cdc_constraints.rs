use std::collections::{BTreeMap, HashMap, HashSet};

use lucid_sv::{ModuleName, ModuleTimingConstraint, NameMap, TimingEndpoint};
use sv_adapter::{SvElaboratedChild, SvElaboratedModule};

/// Filename prefix for Vivado module-scoped XDC files loaded via `read_xdc -ref <sv_module>`.
pub(crate) const VIVADO_REF_XDC_PREFIX: &str = "alchitry_ref_";

/// Extracts `<sv_module>` from a staged scoped XDC path named `alchitry_ref_<sv_module>.xdc`.
pub(crate) fn vivado_ref_module_name(path: &std::path::Path) -> Option<&str> {
    let file_name = path.file_name()?.to_str()?;
    let stem = file_name.strip_prefix(VIVADO_REF_XDC_PREFIX)?;
    stem.strip_suffix(".xdc").filter(|name| !name.is_empty())
}

/// Generates Vivado `read_xdc -ref <sv_module>` XDC snippets for every module reachable from
/// `sv_top` that declares timing/CDC attributes.
///
/// Returns `(sv_module, xdc_contents)` pairs sorted deterministically by `sv_module`.
#[cfg(test)]
pub(crate) fn vivado_ref_xdcs(name_map: &NameMap, sv_top: &str) -> Vec<(String, String)> {
    vivado_ref_xdcs_with_hierarchy(name_map, sv_top, None)
}

/// Like [`vivado_ref_xdcs`], additionally walking an elaborated SV+Lucid hierarchy rooted at
/// `sv_top` so Lucid modules instantiated beneath SystemVerilog tops or SV intermediaries keep
/// their scoped CDC constraints.
pub(crate) fn vivado_ref_xdcs_with_hierarchy(
    name_map: &NameMap,
    sv_top: &str,
    sv_root: Option<&SvElaboratedModule>,
) -> Vec<(String, String)> {
    let mut seeds: Vec<&str> = vec![sv_top];
    if let Some(root) = sv_root {
        seeds.push(root.name.as_str());
        collect_sv_module_names(&root.children, &mut seeds);
    }
    let reachable = reachable_sv_modules(name_map, &seeds);
    let mut by_module: BTreeMap<String, String> = BTreeMap::new();
    for module in name_map.all_modules() {
        if !reachable.contains(module.sv_module.as_str()) || module.timing_constraints.is_empty() {
            continue;
        }
        if by_module.contains_key(&module.sv_module) {
            continue;
        }
        let is_top = module.sv_module == sv_top;
        let xdc = render_vivado_ref_xdc(module, is_top);
        if !xdc.trim().is_empty() {
            by_module.insert(module.sv_module.clone(), xdc);
        }
    }
    by_module.into_iter().collect()
}

/// Generates flat hierarchical Synplify/iCEcube2 SDC constraints for all reachable instances
/// starting at `sv_top`.
#[cfg(test)]
pub(crate) fn icecube_component_sdc(name_map: &NameMap, sv_top: &str) -> String {
    icecube_component_sdc_with_hierarchy(name_map, sv_top, None)
}

/// Like [`icecube_component_sdc`], additionally walking an elaborated SV+Lucid hierarchy rooted at
/// `sv_top` so Lucid and SystemVerilog modules instantiated beneath SystemVerilog tops or SV
/// intermediaries emit their hierarchical SDC paths.
pub(crate) fn icecube_component_sdc_with_hierarchy(
    name_map: &NameMap,
    sv_top: &str,
    sv_root: Option<&SvElaboratedModule>,
) -> String {
    let mut modules_by_sv: HashMap<&str, &ModuleName> = HashMap::new();
    for module in name_map.all_modules() {
        modules_by_sv
            .entry(module.sv_module.as_str())
            .or_insert(module);
    }
    let mut lines = Vec::new();
    if let Some(root) = sv_root {
        let mut stack = Vec::new();
        collect_icecube_sdc_from_sv_module(
            root.name.as_str(),
            &root.children,
            "",
            &modules_by_sv,
            &mut stack,
            &mut lines,
        );
    } else {
        let mut stack = Vec::new();
        collect_icecube_sdc(sv_top, "", &modules_by_sv, &mut stack, &mut lines);
    }
    if lines.is_empty() {
        String::new()
    } else {
        let mut out = String::from("# Auto-generated component CDC constraints from attributes\n");
        for line in lines {
            out.push_str(&line);
            out.push('\n');
        }
        out
    }
}

fn collect_sv_module_names<'a>(children: &'a [SvElaboratedChild], out: &mut Vec<&'a str>) {
    for child in children {
        match child {
            SvElaboratedChild::Instance {
                module_name,
                children,
                ..
            } => {
                out.push(module_name.as_str());
                collect_sv_module_names(children, out);
            }
            SvElaboratedChild::GenerateBlock { children, .. } => {
                collect_sv_module_names(children, out);
            }
        }
    }
}

fn reachable_sv_modules<'a>(name_map: &'a NameMap, seeds: &[&'a str]) -> HashSet<&'a str> {
    let mut modules_by_sv: HashMap<&str, &ModuleName> = HashMap::new();
    for module in name_map.all_modules() {
        modules_by_sv
            .entry(module.sv_module.as_str())
            .or_insert(module);
    }
    let mut visited = HashSet::new();
    let mut pending: Vec<&'a str> = seeds.to_vec();
    while let Some(current) = pending.pop() {
        if !visited.insert(current) {
            continue;
        }
        if let Some(module) = modules_by_sv.get(current) {
            for inst in &module.instances {
                pending.push(inst.sv_module.as_str());
            }
        }
    }
    visited
}

fn constraint_uses_instance_endpoint(constraint: &ModuleTimingConstraint) -> bool {
    match constraint {
        ModuleTimingConstraint::AsyncReg { endpoint }
        | ModuleTimingConstraint::FalsePathEndpoint { endpoint } => {
            matches!(endpoint, TimingEndpoint::Instance { .. })
        }
        ModuleTimingConstraint::CdcMaxDelay { from, to, .. }
        | ModuleTimingConstraint::FalsePath { from, to } => {
            matches!(from, TimingEndpoint::Instance { .. })
                || matches!(to, TimingEndpoint::Instance { .. })
        }
    }
}

fn render_vivado_ref_xdc(module: &ModuleName, is_top: bool) -> String {
    let mut out = if module.lucid_module == module.sv_module {
        format!(
            "# Auto-generated scoped CDC constraints for module `{}`\n",
            module.sv_module
        )
    } else {
        format!(
            "# Auto-generated scoped CDC constraints for module `{}` (SV `{}`)\n",
            module.lucid_module, module.sv_module
        )
    };
    if !is_top
        && module
            .timing_constraints
            .iter()
            .any(constraint_uses_instance_endpoint)
    {
        out.push_str(
            "set _alchitry_inst_name [get_property -quiet NAME [current_instance .]]\n\
             if {$_alchitry_inst_name ne \"\"} {\n\
                 set _alchitry_inst_pfx [string map [list \"\\\\\" \"\\\\\\\\\" {[} {\\[} {]} {\\]} {*} {\\*} {?} {\\?}] $_alchitry_inst_name]\n\
                 append _alchitry_inst_pfx /\n\
             } else {\n\
                 set _alchitry_inst_pfx \"\"\n\
             }\n",
        );
    }
    for constraint in &module.timing_constraints {
        match constraint {
            ModuleTimingConstraint::AsyncReg { endpoint } => {
                if let Some(expr) = vivado_cell_query(endpoint, is_top) {
                    out.push_str(&format!(
                        "set _alchitry_async {expr}\n\
                         if {{[llength $_alchitry_async] > 0}} {{ set_property -quiet ASYNC_REG TRUE $_alchitry_async }}\n"
                    ));
                }
            }
            ModuleTimingConstraint::CdcMaxDelay { from, to, max_ps } => {
                let Some(dst_expr) = vivado_cell_query(to, is_top) else {
                    continue;
                };
                match from {
                    TimingEndpoint::Port { sv_name, indices } => {
                        let pin_filter = vivado_pin_filter(sv_name, indices);
                        let port_pat = vivado_port_patterns(sv_name, indices);
                        let delay_expr = match max_ps {
                            Some(ps) => format!("{:.3}", *ps as f64 / 1000.0),
                            None => "[get_property -min PERIOD $_alchitry_clks]".to_owned(),
                        };
                        out.push_str(&format!(
                            "set _alchitry_dst {dst_expr}\n\
                             set _alchitry_src_pins [get_pins -quiet -of_objects [current_instance .] -filter {{{pin_filter}}}]\n\
                             if {{[llength $_alchitry_src_pins] > 0 && [llength $_alchitry_dst] > 0}} {{\n"
                        ));
                        if max_ps.is_some() {
                            out.push_str(&format!(
                                "    set_max_delay -through $_alchitry_src_pins -to $_alchitry_dst {delay_expr}\n"
                            ));
                        } else {
                            out.push_str(
                                "    set _alchitry_clks [get_clocks -quiet -of_objects $_alchitry_dst]\n\
                                     if {[llength $_alchitry_clks] > 0} {\n\
                                         set_max_delay -through $_alchitry_src_pins -to $_alchitry_dst [get_property -min PERIOD $_alchitry_clks]\n\
                                     }\n",
                            );
                        }
                        out.push_str(&format!(
                            "}} else {{\n\
                                 set _alchitry_src_ports [get_ports -quiet {{{port_pat}}}]\n\
                                 if {{[llength $_alchitry_src_ports] > 0 && [llength $_alchitry_dst] > 0}} {{\n"
                        ));
                        if max_ps.is_some() {
                            out.push_str(&format!(
                                "        set_max_delay -datapath_only -from $_alchitry_src_ports -to $_alchitry_dst {delay_expr}\n"
                            ));
                        } else {
                            out.push_str(
                                "        set _alchitry_clks [get_clocks -quiet -of_objects $_alchitry_dst]\n\
                                         if {[llength $_alchitry_clks] > 0} {\n\
                                             set_max_delay -datapath_only -from $_alchitry_src_ports -to $_alchitry_dst [get_property -min PERIOD $_alchitry_clks]\n\
                                         }\n",
                            );
                        }
                        out.push_str("    }\n}\n");
                    }
                    _ => {
                        let Some(src_expr) = vivado_cell_query(from, is_top) else {
                            continue;
                        };
                        out.push_str(&format!(
                            "set _alchitry_src {src_expr}\n\
                             set _alchitry_dst {dst_expr}\n\
                             if {{[llength $_alchitry_src] > 0 && [llength $_alchitry_dst] > 0}} {{\n"
                        ));
                        if let Some(ps) = max_ps {
                            out.push_str(&format!(
                                "    set_max_delay -datapath_only -from $_alchitry_src -to $_alchitry_dst {:.3}\n",
                                *ps as f64 / 1000.0
                            ));
                        } else {
                            out.push_str(
                                "    set _alchitry_clks [get_clocks -quiet -of_objects [concat $_alchitry_src $_alchitry_dst]]\n\
                                     if {[llength $_alchitry_clks] > 0} {\n\
                                         set _alchitry_period [get_property -min PERIOD $_alchitry_clks]\n\
                                         set_max_delay -datapath_only -from $_alchitry_src -to $_alchitry_dst $_alchitry_period\n\
                                     }\n",
                            );
                        }
                        out.push_str("}\n");
                    }
                }
            }
            ModuleTimingConstraint::FalsePath { from, to } => {
                let Some(dst_expr) = vivado_cell_query(to, is_top) else {
                    continue;
                };
                match from {
                    TimingEndpoint::Port { sv_name, indices } => {
                        let pin_filter = vivado_pin_filter(sv_name, indices);
                        let port_pat = vivado_port_patterns(sv_name, indices);
                        out.push_str(&format!(
                            "set _alchitry_dst {dst_expr}\n\
                             set _alchitry_src_pins [get_pins -quiet -of_objects [current_instance .] -filter {{{pin_filter}}}]\n\
                             if {{[llength $_alchitry_src_pins] > 0 && [llength $_alchitry_dst] > 0}} {{\n\
                                 set_false_path -through $_alchitry_src_pins -to $_alchitry_dst\n\
                             }} else {{\n\
                                 set _alchitry_src_ports [get_ports -quiet {{{port_pat}}}]\n\
                                 if {{[llength $_alchitry_src_ports] > 0 && [llength $_alchitry_dst] > 0}} {{\n\
                                     set_false_path -from $_alchitry_src_ports -to $_alchitry_dst\n\
                                 }}\n\
                             }}\n"
                        ));
                    }
                    _ => {
                        let Some(src_expr) = vivado_cell_query(from, is_top) else {
                            continue;
                        };
                        out.push_str(&format!(
                            "set _alchitry_src {src_expr}\n\
                             set _alchitry_dst {dst_expr}\n\
                             if {{[llength $_alchitry_src] > 0 && [llength $_alchitry_dst] > 0}} {{\n\
                                 set_false_path -from $_alchitry_src -to $_alchitry_dst\n\
                             }}\n"
                        ));
                    }
                }
            }
            ModuleTimingConstraint::FalsePathEndpoint { endpoint } => match endpoint {
                TimingEndpoint::Port { sv_name, indices } => {
                    let pin_filter = vivado_pin_filter(sv_name, indices);
                    let port_pat = vivado_port_patterns(sv_name, indices);
                    out.push_str(&format!(
                        "set _alchitry_fp_pins [get_pins -quiet -of_objects [current_instance .] -filter {{{pin_filter}}}]\n\
                         if {{[llength $_alchitry_fp_pins] > 0}} {{\n\
                             set_false_path -through $_alchitry_fp_pins\n\
                         }} else {{\n\
                             set _alchitry_fp_in_ports [get_ports -quiet -filter {{DIRECTION == IN || DIRECTION == INOUT}} {{{port_pat}}}]\n\
                             if {{[llength $_alchitry_fp_in_ports] > 0}} {{\n\
                                 set_false_path -from $_alchitry_fp_in_ports\n\
                             }}\n\
                             set _alchitry_fp_out_ports [get_ports -quiet -filter {{DIRECTION == OUT || DIRECTION == INOUT}} {{{port_pat}}}]\n\
                             if {{[llength $_alchitry_fp_out_ports] > 0}} {{\n\
                                 set_false_path -to $_alchitry_fp_out_ports\n\
                             }}\n\
                         }}\n"
                    ));
                }
                _ => {
                    if let Some(dst_expr) = vivado_cell_query(endpoint, is_top) {
                        out.push_str(&format!(
                            "set _alchitry_fp_dst {dst_expr}\n\
                             if {{[llength $_alchitry_fp_dst] > 0}} {{\n\
                                 set_false_path -to $_alchitry_fp_dst\n\
                             }}\n"
                        ));
                    }
                }
            },
        }
    }
    out
}

fn vivado_cell_query(endpoint: &TimingEndpoint, is_top: bool) -> Option<String> {
    match endpoint {
        TimingEndpoint::Register { sv_name, indices } => {
            let idx_pat = vivado_escaped_indices(indices);
            if let Some((scope, leaf)) = sv_name.rsplit_once('.') {
                let scope_segs: Vec<&str> = scope.split('.').collect();
                let mut patterns = Vec::new();
                // Vivado names generate blocks inside a module with `.` (e.g. `gen_lane[0].x_reg[0]`)
                // and in hierarchical/unflattened flows with `/` (e.g. `gen_lane[0]/x_reg[0]`).
                // Omit `-hier` so Vivado resolves both relative to `[current_instance .]` without
                // over-matching identically named generate blocks in child instances.
                for sep in ['.', '/'] {
                    for prefix in vivado_scope_variants(&scope_segs, sep) {
                        patterns.push(format!("{prefix}{sep}{leaf}_reg{idx_pat}"));
                        patterns.push(format!("{prefix}{sep}{leaf}_reg{idx_pat}\\[*\\]"));
                    }
                }
                Some(format!(
                    "[get_cells -quiet -filter {{IS_SEQUENTIAL}} {{{}}}]",
                    patterns.join(" ")
                ))
            } else {
                Some(format!(
                    "[get_cells -quiet -filter {{IS_SEQUENTIAL}} {{{sv_name}_reg{idx_pat} {sv_name}_reg{idx_pat}\\[*\\]}}]"
                ))
            }
        }
        TimingEndpoint::Instance { sv_name, indices } => {
            let mut rel_patterns = Vec::new();
            if let Some((scope, leaf)) = sv_name.rsplit_once('.') {
                let scope_segs: Vec<&str> = scope.split('.').collect();
                let idx_pat = vivado_escaped_indices(indices);
                for sep in ['.', '/'] {
                    for prefix in vivado_scope_variants(&scope_segs, sep) {
                        if indices.is_empty() {
                            rel_patterns.push(format!("{prefix}{sep}{leaf}/*"));
                            rel_patterns.push(format!("{prefix}{sep}{leaf}\\[*\\]/*"));
                        } else {
                            rel_patterns.push(format!("{prefix}{sep}{leaf}{idx_pat}/*"));
                        }
                    }
                }
            } else if indices.is_empty() {
                rel_patterns.push(format!("{sv_name}/*"));
                rel_patterns.push(format!("{sv_name}\\[*\\]/*"));
            } else {
                let idx_pat = vivado_escaped_indices(indices);
                rel_patterns.push(format!("{sv_name}{idx_pat}/*"));
            }

            if is_top {
                let clauses: Vec<String> = rel_patterns
                    .into_iter()
                    .map(|pat| format!("NAME =~ {pat}"))
                    .collect();
                Some(format!(
                    "[get_cells -quiet -hier -filter {{IS_SEQUENTIAL && ({})}}]",
                    clauses.join(" || ")
                ))
            } else {
                // Anchor `-hier` to `[current_instance .]` so identically named generate blocks or
                // sub-instances nested deeper inside children are never matched.
                let clauses: Vec<String> = rel_patterns
                    .into_iter()
                    .map(|pat| format!("NAME =~ __PFX__{pat}"))
                    .collect();
                Some(format!(
                    "[get_cells -quiet -hier -filter [string map [list __PFX__ $_alchitry_inst_pfx] {{IS_SEQUENTIAL && ({})}}]]",
                    clauses.join(" || ")
                ))
            }
        }
        TimingEndpoint::Port { .. } => None,
    }
}

/// Expands generate-block path segments into Vivado glob path prefixes that match both
/// non-indexed (`generate if`: `gen_blk`) and indexed (`generate for`: `gen_blk\[*\]`)
/// hierarchy names using `sep` (`.` or `/`). Caps exact expansion at depth 3 to avoid
/// combinatorial blowup.
fn vivado_scope_variants(segments: &[&str], sep: char) -> Vec<String> {
    if segments.len() > 3 {
        let sep_str = sep.to_string();
        return vec![
            segments
                .iter()
                .map(|seg| format!("{seg}*"))
                .collect::<Vec<_>>()
                .join(&sep_str),
        ];
    }
    let mut acc = vec![String::new()];
    for seg in segments {
        let mut next = Vec::with_capacity(acc.len() * 2);
        for prefix in &acc {
            for candidate in [(*seg).to_owned(), format!("{seg}\\[*\\]")] {
                if prefix.is_empty() {
                    next.push(candidate);
                } else {
                    next.push(format!("{prefix}{sep}{candidate}"));
                }
            }
        }
        acc = next;
    }
    acc
}

fn vivado_escaped_indices(indices: &[u32]) -> String {
    let mut out = String::new();
    for idx in indices {
        out.push_str(&format!("\\[{idx}\\]"));
    }
    out
}

fn vivado_pin_filter(sv_name: &str, indices: &[u32]) -> String {
    if indices.is_empty() {
        format!("REF_PIN_NAME == {sv_name} || REF_PIN_NAME =~ {sv_name}\\[*\\]")
    } else {
        let idx_pat = vivado_escaped_indices(indices);
        format!("REF_PIN_NAME == {sv_name}{idx_pat} || REF_PIN_NAME =~ {sv_name}{idx_pat}\\[*\\]")
    }
}

fn vivado_port_patterns(sv_name: &str, indices: &[u32]) -> String {
    let idx_pat = vivado_escaped_indices(indices);
    format!("{sv_name}{idx_pat} {sv_name}{idx_pat}\\[*\\]")
}

fn emit_module_icecube_sdc(module: &ModuleName, prefix: &str, lines: &mut Vec<String>) {
    for constraint in &module.timing_constraints {
        match constraint {
            ModuleTimingConstraint::AsyncReg { .. } => {}
            ModuleTimingConstraint::CdcMaxDelay { from, to, max_ps } => {
                let from_sel = icecube_endpoint_selector(prefix, from);
                let to_sel = icecube_endpoint_selector(prefix, to);
                let delay_ns = max_ps.map_or(10.0, |ps| ps as f64 / 1000.0);
                lines.push(format!(
                    "set_max_delay {delay_ns:.3} -from {from_sel} -to {to_sel}"
                ));
            }
            ModuleTimingConstraint::FalsePath { from, to } => {
                let from_sel = icecube_endpoint_selector(prefix, from);
                let to_sel = icecube_endpoint_selector(prefix, to);
                lines.push(format!("set_false_path -from {from_sel} -to {to_sel}"));
            }
            ModuleTimingConstraint::FalsePathEndpoint { endpoint } => {
                let sel = icecube_endpoint_selector(prefix, endpoint);
                match endpoint {
                    TimingEndpoint::Port { .. } => {
                        lines.push(format!("set_false_path -through {sel}"));
                    }
                    TimingEndpoint::Register { .. } | TimingEndpoint::Instance { .. } => {
                        lines.push(format!("set_false_path -to {sel}"));
                    }
                }
            }
        }
    }
}

fn collect_icecube_sdc_from_sv_module<'a>(
    sv_module: &'a str,
    children: &'a [SvElaboratedChild],
    prefix: &str,
    modules_by_sv: &HashMap<&'a str, &'a ModuleName>,
    stack: &mut Vec<&'a str>,
    lines: &mut Vec<String>,
) {
    if stack.contains(&sv_module) {
        return;
    }
    stack.push(sv_module);
    if let Some(module) = modules_by_sv.get(sv_module) {
        emit_module_icecube_sdc(module, prefix, lines);
    }
    if children.is_empty() {
        if let Some(module) = modules_by_sv.get(sv_module) {
            for inst in &module.instances {
                let child_prefix = join_icecube_prefix(prefix, &inst.sv_name, inst.array_dims > 0);
                collect_icecube_sdc(&inst.sv_module, &child_prefix, modules_by_sv, stack, lines);
            }
        }
    } else {
        collect_icecube_sdc_from_sv_children(children, prefix, modules_by_sv, stack, lines);
    }
    stack.pop();
}

fn collect_icecube_sdc_from_sv_children<'a>(
    children: &'a [SvElaboratedChild],
    prefix: &str,
    modules_by_sv: &HashMap<&'a str, &'a ModuleName>,
    stack: &mut Vec<&'a str>,
    lines: &mut Vec<String>,
) {
    for child in children {
        match child {
            SvElaboratedChild::Instance {
                instance_name,
                module_name,
                dims,
                children,
                ..
            } => {
                let child_prefix = join_icecube_prefix(
                    prefix,
                    instance_name,
                    dims.as_deref().is_some_and(|d| !d.is_empty()),
                );
                collect_icecube_sdc_from_sv_module(
                    module_name.as_str(),
                    children,
                    &child_prefix,
                    modules_by_sv,
                    stack,
                    lines,
                );
            }
            SvElaboratedChild::GenerateBlock { label, children } => {
                let block_prefix = if label.is_empty() {
                    prefix.to_owned()
                } else if prefix.is_empty() {
                    label.clone()
                } else {
                    format!("{prefix}.{label}")
                };
                collect_icecube_sdc_from_sv_children(
                    children,
                    &block_prefix,
                    modules_by_sv,
                    stack,
                    lines,
                );
            }
        }
    }
}

fn join_icecube_prefix(prefix: &str, name: &str, is_array: bool) -> String {
    let scoped_name = icecube_wildcard_generate_scopes(name);
    if prefix.is_empty() {
        if is_array {
            format!("{scoped_name}*")
        } else {
            scoped_name
        }
    } else if is_array {
        format!("{prefix}.{scoped_name}*")
    } else {
        format!("{prefix}.{scoped_name}")
    }
}

fn icecube_wildcard_generate_scopes(sv_name: &str) -> String {
    let Some((scope, leaf)) = sv_name.rsplit_once('.') else {
        return sv_name.to_owned();
    };
    let wild_scope = scope
        .split('.')
        .map(|seg| format!("{seg}*"))
        .collect::<Vec<_>>()
        .join(".");
    format!("{wild_scope}.{leaf}")
}

fn collect_icecube_sdc<'a>(
    sv_module: &'a str,
    prefix: &str,
    modules_by_sv: &HashMap<&'a str, &'a ModuleName>,
    stack: &mut Vec<&'a str>,
    lines: &mut Vec<String>,
) {
    if stack.contains(&sv_module) {
        return;
    }
    let Some(module) = modules_by_sv.get(sv_module) else {
        return;
    };
    stack.push(sv_module);
    emit_module_icecube_sdc(module, prefix, lines);
    for inst in &module.instances {
        let child_prefix = join_icecube_prefix(prefix, &inst.sv_name, inst.array_dims > 0);
        collect_icecube_sdc(&inst.sv_module, &child_prefix, modules_by_sv, stack, lines);
    }
    stack.pop();
}

fn icecube_endpoint_selector(prefix: &str, endpoint: &TimingEndpoint) -> String {
    let join = |leaf: &str| {
        if prefix.is_empty() {
            leaf.to_owned()
        } else {
            format!("{prefix}.{leaf}")
        }
    };
    match endpoint {
        TimingEndpoint::Register { sv_name, indices } => {
            let mut pat = icecube_wildcard_generate_scopes(sv_name);
            for idx in indices {
                pat.push_str(&format!("[{idx}]"));
            }
            format!("[get_cells {{{}*}}]", join(&pat))
        }
        TimingEndpoint::Instance { sv_name, indices } => {
            let mut pat = icecube_wildcard_generate_scopes(sv_name);
            for idx in indices {
                pat.push_str(&format!("[{idx}]"));
            }
            format!("[get_cells {{{}.*}}]", join(&pat))
        }
        TimingEndpoint::Port { sv_name, indices } => {
            let mut pat = sv_name.clone();
            for idx in indices {
                pat.push_str(&format!("[{idx}]"));
            }
            if prefix.is_empty() {
                format!("[get_ports {{{pat}*}}]")
            } else {
                format!("[get_pins {{{}*}}]", join(&pat))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use lucid_sv::{InstanceName, ModuleName, ModuleTimingConstraint, NameMap, TimingEndpoint};

    use super::{icecube_component_sdc, vivado_ref_module_name, vivado_ref_xdcs};

    fn sample_name_map() -> NameMap {
        NameMap {
            modules: vec![
                ModuleName {
                    lucid_module: "alchitry_top".into(),
                    lucid_file: "source/alchitry_top.luc".into(),
                    sv_module: "alchitry_top".into(),
                    sv_file: "alchitry_top.sv".into(),
                    signals: vec![],
                    instances: vec![
                        InstanceName {
                            lucid_name: "fifo".into(),
                            sv_name: "fifo".into(),
                            lucid_module: "async_fifo".into(),
                            sv_module: "async_fifo".into(),
                            array_dims: 0,
                            start: 0,
                            end: 0,
                        },
                        InstanceName {
                            lucid_name: "reset_cond".into(),
                            sv_name: "reset_cond".into(),
                            lucid_module: "reset_conditioner".into(),
                            sv_module: "reset_conditioner".into(),
                            array_dims: 0,
                            start: 0,
                            end: 0,
                        },
                    ],
                    timing_constraints: vec![],
                },
                ModuleName {
                    lucid_module: "async_fifo".into(),
                    lucid_file: "async_fifo.luc".into(),
                    sv_module: "async_fifo".into(),
                    sv_file: "async_fifo.sv".into(),
                    signals: vec![],
                    instances: vec![],
                    timing_constraints: vec![
                        ModuleTimingConstraint::AsyncReg {
                            endpoint: TimingEndpoint::Register {
                                sv_name: "D_rsync_q".into(),
                                indices: vec![],
                            },
                        },
                        ModuleTimingConstraint::CdcMaxDelay {
                            from: TimingEndpoint::Register {
                                sv_name: "D_gwsync_q".into(),
                                indices: vec![],
                            },
                            to: TimingEndpoint::Register {
                                sv_name: "D_rsync_q".into(),
                                indices: vec![0],
                            },
                            max_ps: None,
                        },
                    ],
                },
                ModuleName {
                    lucid_module: "reset_conditioner".into(),
                    lucid_file: "reset_conditioner.luc".into(),
                    sv_module: "reset_conditioner".into(),
                    sv_file: "reset_conditioner.sv".into(),
                    signals: vec![],
                    instances: vec![],
                    timing_constraints: vec![ModuleTimingConstraint::FalsePath {
                        from: TimingEndpoint::Port {
                            sv_name: "in".into(),
                            indices: vec![],
                        },
                        to: TimingEndpoint::Register {
                            sv_name: "D_stage_q".into(),
                            indices: vec![],
                        },
                    }],
                },
                ModuleName {
                    lucid_module: "unused_sync".into(),
                    lucid_file: "unused_sync.luc".into(),
                    sv_module: "unused_sync".into(),
                    sv_file: "unused_sync.sv".into(),
                    signals: vec![],
                    instances: vec![],
                    timing_constraints: vec![ModuleTimingConstraint::AsyncReg {
                        endpoint: TimingEndpoint::Register {
                            sv_name: "D_s_q".into(),
                            indices: vec![],
                        },
                    }],
                },
            ],
            sv_modules: vec![],
        }
    }

    #[test]
    fn vivado_ref_xdcs_emit_only_reachable_modules_with_safe_tcl_guards() {
        let name_map = sample_name_map();
        let refs = vivado_ref_xdcs(&name_map, "alchitry_top");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].0, "async_fifo");
        assert!(refs[0].1.contains("set_property -quiet ASYNC_REG TRUE"));
        assert!(refs[0].1.contains("D_gwsync_q_reg"));
        assert!(refs[0].1.contains(r"D_rsync_q_reg\[0\]"));
        assert!(refs[0].1.contains("get_property -min PERIOD"));
        assert!(refs[0].1.contains("set_max_delay -datapath_only"));

        assert_eq!(refs[1].0, "reset_conditioner");
        assert!(
            refs[1]
                .1
                .contains("set_false_path -through $_alchitry_src_pins")
        );
        assert!(refs[1].1.contains("D_stage_q_reg"));
        assert_eq!(
            vivado_ref_module_name(std::path::Path::new(
                "constraint/alchitry_ref_async_fifo.xdc"
            )),
            Some("async_fifo")
        );
        assert_eq!(
            vivado_ref_module_name(std::path::Path::new("constraint/alchitry.xdc")),
            None
        );
    }

    #[test]
    fn icecube_component_sdc_walks_hierarchy_and_emits_flat_paths() {
        let name_map = sample_name_map();
        let sdc = icecube_component_sdc(&name_map, "alchitry_top");
        assert!(sdc.contains("set_max_delay 10.000 -from [get_cells {fifo.D_gwsync_q*}] -to [get_cells {fifo.D_rsync_q[0]*}]"));
        assert!(sdc.contains("set_false_path -from [get_pins {reset_cond.in*}] -to [get_cells {reset_cond.D_stage_q*}]"));
        assert!(!sdc.contains("unused_sync"));
        assert!(!sdc.contains("ASYNC_REG"));
    }

    #[test]
    fn sv_top_and_sv_intermediary_emit_lucid_cdc_xdcs_and_sdcs() {
        use alchitry_diagnostics::FileId;
        use std::path::PathBuf;
        use sv_adapter::{SvElaborationSession, SvSource};

        let name_map = sample_name_map();
        let sv_sources = vec![SvSource {
            file: FileId(1),
            path: PathBuf::from("sv_top.sv"),
            text: r#"
module sv_top (input logic clk, input logic rst_n);
    sv_mid u_mid (.clk(clk), .rst_n(rst_n));
endmodule
module sv_mid (input logic clk, input logic rst_n);
    reset_conditioner u_rst (.clk(clk), .in(rst_n));
    generate
        if (1) begin : gen_fifo
            async_fifo u_fifo (.wclk(clk));
        end
    endgenerate
endmodule
module reset_conditioner (input logic clk, input logic in);
endmodule
module async_fifo (input logic wclk);
endmodule
"#
            .to_owned(),
        }];
        let session = SvElaborationSession::new(&sv_sources, &[], &[]).expect("elaborate session");
        let root = session
            .elaborate_module("sv_top", &[])
            .expect("elaborate sv_top");

        let refs = super::vivado_ref_xdcs_with_hierarchy(&name_map, "sv_top", Some(&root));
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].0, "async_fifo");
        assert_eq!(refs[1].0, "reset_conditioner");

        let sdc = super::icecube_component_sdc_with_hierarchy(&name_map, "sv_top", Some(&root));
        assert!(
            sdc.contains("set_false_path -from [get_pins {u_mid.u_rst.in*}] -to [get_cells {u_mid.u_rst.D_stage_q*}]"),
            "{sdc}"
        );
        assert!(
            sdc.contains("set_max_delay 10.000 -from [get_cells {u_mid.gen_fifo.u_fifo.D_gwsync_q*}] -to [get_cells {u_mid.gen_fifo.u_fifo.D_rsync_q[0]*}]"),
            "{sdc}"
        );
        assert!(!sdc.contains("unused_sync"), "{sdc}");
    }

    #[test]
    fn sv_native_cdc_attributes_emit_vivado_ref_xdc_and_icecube_sdc() {
        let name_map = NameMap {
            modules: Vec::new(),
            sv_modules: vec![
                ModuleName {
                    lucid_module: "sv_top".into(),
                    lucid_file: "source/sv_top.sv".into(),
                    sv_module: "sv_top".into(),
                    sv_file: "source/sv_top.sv".into(),
                    signals: vec![],
                    instances: vec![InstanceName {
                        lucid_name: "u_sync".into(),
                        sv_name: "u_sync".into(),
                        lucid_module: "cdc_sync".into(),
                        sv_module: "cdc_sync".into(),
                        array_dims: 0,
                        start: 0,
                        end: 0,
                    }],
                    timing_constraints: vec![ModuleTimingConstraint::FalsePathEndpoint {
                        endpoint: TimingEndpoint::Port {
                            sv_name: "async_rst_n".into(),
                            indices: vec![],
                        },
                    }],
                },
                ModuleName {
                    lucid_module: "cdc_sync".into(),
                    lucid_file: "source/cdc_sync.sv".into(),
                    sv_module: "cdc_sync".into(),
                    sv_file: "source/cdc_sync.sv".into(),
                    signals: vec![],
                    instances: vec![],
                    timing_constraints: vec![
                        ModuleTimingConstraint::AsyncReg {
                            endpoint: TimingEndpoint::Register {
                                sv_name: "sync_ff".into(),
                                indices: vec![],
                            },
                        },
                        ModuleTimingConstraint::CdcMaxDelay {
                            from: TimingEndpoint::Register {
                                sv_name: "src_gray".into(),
                                indices: vec![],
                            },
                            to: TimingEndpoint::Register {
                                sv_name: "sync_ff".into(),
                                indices: vec![0],
                            },
                            max_ps: Some(5_000),
                        },
                        ModuleTimingConstraint::FalsePathEndpoint {
                            endpoint: TimingEndpoint::Register {
                                sv_name: "meta_ff".into(),
                                indices: vec![],
                            },
                        },
                    ],
                },
            ],
        };

        let refs = vivado_ref_xdcs(&name_map, "sv_top");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].0, "cdc_sync");
        assert!(refs[0].1.contains("set_property -quiet ASYNC_REG TRUE"));
        assert!(refs[0].1.contains("sync_ff_reg"));
        assert!(refs[0].1.contains(
            "set_max_delay -datapath_only -from $_alchitry_src -to $_alchitry_dst 5.000"
        ));
        assert!(refs[0].1.contains("meta_ff_reg"));
        assert!(refs[0].1.contains("set_false_path -to $_alchitry_fp_dst"));

        assert_eq!(refs[1].0, "sv_top");
        assert!(
            refs[1]
                .1
                .contains("set_false_path -from $_alchitry_fp_in_ports")
        );

        let sdc = icecube_component_sdc(&name_map, "sv_top");
        assert!(
            sdc.contains("set_false_path -through [get_ports {async_rst_n*}]"),
            "{sdc}"
        );
        assert!(
            sdc.contains("set_max_delay 5.000 -from [get_cells {u_sync.src_gray*}] -to [get_cells {u_sync.sync_ff[0]*}]"),
            "{sdc}"
        );
        assert!(
            sdc.contains("set_false_path -to [get_cells {u_sync.meta_ff*}]"),
            "{sdc}"
        );
    }

    #[test]
    fn generate_scoped_sv_cdc_constraints_emit_hier_vivado_and_wildcard_sdc() {
        let gen_constraints = vec![
            ModuleTimingConstraint::AsyncReg {
                endpoint: TimingEndpoint::Register {
                    sv_name: "gen_lane.sync_ff".into(),
                    indices: vec![],
                },
            },
            ModuleTimingConstraint::FalsePathEndpoint {
                endpoint: TimingEndpoint::Register {
                    sv_name: "gen_lane.meta_ff".into(),
                    indices: vec![],
                },
            },
            ModuleTimingConstraint::CdcMaxDelay {
                from: TimingEndpoint::Register {
                    sv_name: "gen_lane.src_gray".into(),
                    indices: vec![],
                },
                to: TimingEndpoint::Instance {
                    sv_name: "gen_lane.u_sync".into(),
                    indices: vec![],
                },
                max_ps: Some(5_000),
            },
        ];
        let name_map = NameMap {
            modules: Vec::new(),
            sv_modules: vec![
                ModuleName {
                    lucid_module: "sv_gen_top".into(),
                    lucid_file: "source/sv_gen_top.sv".into(),
                    sv_module: "sv_gen_top".into(),
                    sv_file: "source/sv_gen_top.sv".into(),
                    signals: vec![],
                    instances: vec![InstanceName {
                        lucid_name: "u_child".into(),
                        sv_name: "u_child".into(),
                        lucid_module: "sv_gen_child".into(),
                        sv_module: "sv_gen_child".into(),
                        array_dims: 0,
                        start: 0,
                        end: 0,
                    }],
                    timing_constraints: gen_constraints.clone(),
                },
                ModuleName {
                    lucid_module: "sv_gen_child".into(),
                    lucid_file: "source/sv_gen_child.sv".into(),
                    sv_module: "sv_gen_child".into(),
                    sv_file: "source/sv_gen_child.sv".into(),
                    signals: vec![],
                    instances: vec![],
                    timing_constraints: gen_constraints,
                },
            ],
        };

        let refs = vivado_ref_xdcs(&name_map, "sv_gen_top");
        assert_eq!(refs.len(), 2);
        let child_xdc = &refs
            .iter()
            .find(|(name, _)| name == "sv_gen_child")
            .expect("child XDC")
            .1;
        let top_xdc = &refs
            .iter()
            .find(|(name, _)| name == "sv_gen_top")
            .expect("top XDC")
            .1;

        // Top-level XDC is loaded without `-ref`, so neither Registers nor Instances use `*/...`.
        assert!(!top_xdc.contains("NAME =~ */"), "{top_xdc}");
        assert!(
            top_xdc.contains(r"gen_lane.sync_ff_reg")
                && top_xdc.contains(r"gen_lane\[*\].sync_ff_reg")
                && top_xdc.contains(r"gen_lane/sync_ff_reg")
                && top_xdc.contains(r"gen_lane\[*\]/sync_ff_reg")
                && top_xdc.contains(r"gen_lane\[*\].meta_ff_reg")
                && top_xdc.contains("set_false_path -to $_alchitry_fp_dst")
                && top_xdc.contains(r"NAME =~ gen_lane.u_sync/*")
                && top_xdc.contains(r"NAME =~ gen_lane\[*\].u_sync/*")
                && top_xdc.contains(r"NAME =~ gen_lane/u_sync/*")
                && top_xdc.contains(r"NAME =~ gen_lane\[*\]/u_sync/*"),
            "{top_xdc}"
        );

        // Child `-ref` XDC anchors Registers directly to `current_instance` (no `-hier` / `*/`)
        // and anchors `-hier` Instance filters to `$_alchitry_inst_pfx`.
        assert!(!child_xdc.contains("NAME =~ */"), "{child_xdc}");
        assert!(
            child_xdc.contains(
                "set _alchitry_inst_name [get_property -quiet NAME [current_instance .]]"
            ) && child_xdc
                .contains(r#"string map [list "\\" "\\\\" {[} {\[} {]} {\]} {*} {\*} {?} {\?}]"#)
                && !child_xdc.contains(r"{\}")
                && child_xdc.contains(r"gen_lane.sync_ff_reg")
                && child_xdc.contains(r"gen_lane\[*\].sync_ff_reg")
                && child_xdc.contains(r"NAME =~ __PFX__gen_lane.u_sync/*")
                && child_xdc.contains(r"NAME =~ __PFX__gen_lane\[*\].u_sync/*")
                && child_xdc.contains(r"NAME =~ __PFX__gen_lane/u_sync/*")
                && child_xdc.contains(r"NAME =~ __PFX__gen_lane\[*\]/u_sync/*"),
            "{child_xdc}"
        );

        let sdc = icecube_component_sdc(&name_map, "sv_gen_top");
        assert!(
            sdc.contains("set_false_path -to [get_cells {gen_lane*.meta_ff*}]"),
            "{sdc}"
        );
        assert!(
            sdc.contains(
                "set_max_delay 5.000 -from [get_cells {gen_lane*.src_gray*}] -to [get_cells {gen_lane*.u_sync.*}]"
            ),
            "{sdc}"
        );
    }

    /// Minimal Tcl `string match` / Vivado glob matcher (`*`, `?`, `[...]`, and `\` escapes)
    /// used to verify generated XDC queries against realistic Vivado post-synthesis cell paths.
    fn tcl_glob_matches(pattern: &str, text: &str) -> bool {
        fn rec(p: &[u8], t: &[u8]) -> bool {
            if p.is_empty() {
                return t.is_empty();
            }
            match p[0] {
                b'*' => {
                    for split in 0..=t.len() {
                        if rec(&p[1..], &t[split..]) {
                            return true;
                        }
                    }
                    false
                }
                b'?' => !t.is_empty() && rec(&p[1..], &t[1..]),
                b'\\' if p.len() >= 2 => !t.is_empty() && t[0] == p[1] && rec(&p[2..], &t[1..]),
                b'[' => {
                    let Some(end) = p[1..].iter().position(|&b| b == b']') else {
                        return !t.is_empty() && t[0] == b'[' && rec(&p[1..], &t[1..]);
                    };
                    let class = &p[1..1 + end];
                    !t.is_empty() && class.contains(&t[0]) && rec(&p[2 + end..], &t[1..])
                }
                ch => !t.is_empty() && t[0] == ch && rec(&p[1..], &t[1..]),
            }
        }
        rec(pattern.as_bytes(), text.as_bytes())
    }

    fn escape_vivado_glob_prefix(inst_name: &str) -> String {
        let mut out = String::with_capacity(inst_name.len() + 8);
        for ch in inst_name.chars() {
            if matches!(ch, '[' | ']' | '*' | '?') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('/');
        out
    }

    #[test]
    fn vivado_generated_queries_match_real_vivado_netlist_paths_without_overmatching() {
        // Verify Register query patterns relative to `current_instance`.
        let reg_query = super::vivado_cell_query(
            &TimingEndpoint::Register {
                sv_name: "gen_lane.sync_ff".into(),
                indices: vec![],
            },
            false,
        )
        .expect("register query");
        let pat_list = reg_query
            .rsplit_once('{')
            .and_then(|(_, tail)| tail.strip_suffix("}]"))
            .expect("pattern list in get_cells");
        let reg_patterns: Vec<&str> = pat_list.split_whitespace().collect();
        let matches_reg = |rel_cell: &str| {
            // Without `-hier`, Vivado requires matching `/` depth (no `*` across `/`).
            reg_patterns.iter().any(|pat| {
                pat.matches('/').count() == rel_cell.matches('/').count()
                    && tcl_glob_matches(pat, rel_cell)
            })
        };

        assert!(matches_reg("gen_lane[0].sync_ff_reg"));
        assert!(matches_reg("gen_lane[3].sync_ff_reg[7]"));
        assert!(matches_reg("gen_lane.sync_ff_reg[0]"));
        assert!(matches_reg("gen_lane[0]/sync_ff_reg[0]"));
        assert!(!matches_reg("u_other/gen_lane[0].sync_ff_reg[0]"));
        assert!(!matches_reg("u_other/gen_lane[0]/sync_ff_reg[0]"));

        // Verify Instance `-hier` query anchored to `[current_instance .]` with brackets in prefix.
        let inst_query = super::vivado_cell_query(
            &TimingEndpoint::Instance {
                sv_name: "gen_lane.u_sync".into(),
                indices: vec![],
            },
            false,
        )
        .expect("instance query");
        let filter_body = inst_query
            .split("IS_SEQUENTIAL && (")
            .nth(1)
            .and_then(|s| s.strip_suffix(")}]]"))
            .expect("filter clauses");
        let inst_pfx = escape_vivado_glob_prefix("u_top/gen_outer[12].u_mid");
        let inst_patterns: Vec<String> = filter_body
            .split(" || ")
            .map(|clause| {
                clause
                    .strip_prefix("NAME =~ ")
                    .expect("NAME clause")
                    .replace("__PFX__", &inst_pfx)
            })
            .collect();
        let matches_inst = |full_cell: &str| {
            inst_patterns
                .iter()
                .any(|pat| tcl_glob_matches(pat, full_cell))
        };

        assert!(matches_inst(
            "u_top/gen_outer[12].u_mid/gen_lane[0].u_sync/u_deep/ff_reg[0]"
        ));
        assert!(matches_inst(
            "u_top/gen_outer[12].u_mid/gen_lane[0].u_sync[1]/ff_reg"
        ));
        assert!(matches_inst(
            "u_top/gen_outer[12].u_mid/gen_lane[0]/u_sync/ff_reg[0]"
        ));
        // Must NOT match sibling instance index (`[1]` vs escaped `[12]`).
        assert!(!matches_inst(
            "u_top/gen_outer[1].u_mid/gen_lane[0].u_sync/ff_reg[0]"
        ));
        // Must NOT over-match identically named generate block inside a child instance.
        assert!(!matches_inst(
            "u_top/gen_outer[12].u_mid/u_other/gen_lane[0].u_sync/ff_reg[0]"
        ));
    }
}
