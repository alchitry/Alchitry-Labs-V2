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
#[cfg_attr(not(test), allow(dead_code))]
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
    for module in &name_map.modules {
        if !reachable.contains(module.sv_module.as_str()) || module.timing_constraints.is_empty() {
            continue;
        }
        let xdc = render_vivado_ref_xdc(module);
        if !xdc.trim().is_empty() {
            by_module.insert(module.sv_module.clone(), xdc);
        }
    }
    by_module.into_iter().collect()
}

/// Generates flat hierarchical Synplify/iCEcube2 SDC constraints for all reachable instances
/// starting at `sv_top`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn icecube_component_sdc(name_map: &NameMap, sv_top: &str) -> String {
    icecube_component_sdc_with_hierarchy(name_map, sv_top, None)
}

/// Like [`icecube_component_sdc`], additionally walking an elaborated SV+Lucid hierarchy rooted at
/// `sv_top` so Lucid modules instantiated beneath SystemVerilog tops or SV intermediaries emit
/// their hierarchical SDC paths.
pub(crate) fn icecube_component_sdc_with_hierarchy(
    name_map: &NameMap,
    sv_top: &str,
    sv_root: Option<&SvElaboratedModule>,
) -> String {
    let modules_by_sv: HashMap<&str, &ModuleName> = name_map
        .modules
        .iter()
        .map(|module| (module.sv_module.as_str(), module))
        .collect();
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
        let mut out =
            String::from("# Auto-generated component CDC constraints from Lucid attributes\n");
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
    let modules_by_sv: HashMap<&str, &ModuleName> = name_map
        .modules
        .iter()
        .map(|module| (module.sv_module.as_str(), module))
        .collect();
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

fn render_vivado_ref_xdc(module: &ModuleName) -> String {
    let mut out = format!(
        "# Auto-generated scoped CDC constraints for Lucid module `{}` (SV `{}`)\n",
        module.lucid_module, module.sv_module
    );
    for constraint in &module.timing_constraints {
        match constraint {
            ModuleTimingConstraint::AsyncReg { endpoint } => {
                if let Some(expr) = vivado_cell_query(endpoint) {
                    out.push_str(&format!(
                        "set _alchitry_async {expr}\n\
                         if {{[llength $_alchitry_async] > 0}} {{ set_property -quiet ASYNC_REG TRUE $_alchitry_async }}\n"
                    ));
                }
            }
            ModuleTimingConstraint::CdcMaxDelay { from, to, max_ps } => {
                let Some(dst_expr) = vivado_cell_query(to) else {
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
                        let Some(src_expr) = vivado_cell_query(from) else {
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
                let Some(dst_expr) = vivado_cell_query(to) else {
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
                        let Some(src_expr) = vivado_cell_query(from) else {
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
        }
    }
    out
}

fn vivado_cell_query(endpoint: &TimingEndpoint) -> Option<String> {
    match endpoint {
        TimingEndpoint::Register { sv_name, indices } => {
            let idx_pat = vivado_escaped_indices(indices);
            Some(format!(
                "[get_cells -quiet -filter {{IS_SEQUENTIAL}} {{{sv_name}_reg{idx_pat} {sv_name}_reg{idx_pat}\\[*\\]}}]"
            ))
        }
        TimingEndpoint::Instance { sv_name, indices } => {
            if indices.is_empty() {
                Some(format!(
                    "[get_cells -quiet -hier -filter {{IS_SEQUENTIAL && (NAME =~ */{sv_name}/* || NAME =~ {sv_name}/* || NAME =~ */{sv_name}\\[*\\]/* || NAME =~ {sv_name}\\[*\\]/*)}}]"
                ))
            } else {
                let idx_pat = vivado_escaped_indices(indices);
                Some(format!(
                    "[get_cells -quiet -hier -filter {{IS_SEQUENTIAL && (NAME =~ */{sv_name}{idx_pat}/* || NAME =~ {sv_name}{idx_pat}/*)}}]"
                ))
            }
        }
        TimingEndpoint::Port { .. } => None,
    }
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
    if prefix.is_empty() {
        if is_array {
            format!("{name}*")
        } else {
            name.to_owned()
        }
    } else if is_array {
        format!("{prefix}.{name}*")
    } else {
        format!("{prefix}.{name}")
    }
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
            let mut pat = sv_name.clone();
            for idx in indices {
                pat.push_str(&format!("[{idx}]"));
            }
            format!("[get_cells {{{}*}}]", join(&pat))
        }
        TimingEndpoint::Instance { sv_name, indices } => {
            let mut pat = sv_name.clone();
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
}
