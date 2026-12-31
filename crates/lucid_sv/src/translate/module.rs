use std::collections::{HashMap, HashSet};

use lucid_analysis::{
    Db, ModuleRef, ModuleTypes,
    value::{StructType, Width},
};
use lucid_syntax::ast;
use num_traits::ToPrimitive;

use crate::{
    InstanceName, ModuleTimingConstraint, SignalName, SignalShape, StructFieldShape,
    TimingEndpoint,
    names::{dff_name, instance_port_name, signal_name},
};

use super::{
    Translator, comma_suffix, enum_bit_width, enum_member_name, expr::SignalMode, find_ast_module,
    instances::Connections, push_localparam, resolve_struct_sv_type, strip_dff_suffix,
};

pub(crate) struct SequentialDff {
    pub(super) clock: String,
    pub(super) reset: Option<String>,
    pub(super) async_reset: bool,
    pub(super) q: String,
    pub(super) d: String,
    pub(super) init: String,
}

/// Text sections of a module that must appear in declaration-before-use order.
#[derive(Default)]
pub(super) struct ModuleSections {
    pub(super) declarations: String,
    pub(super) instance_declarations: String,
    pub(super) instances: String,
    pub(super) assigns: String,
    pub(super) always: String,
}

fn width_to_signal_shape(
    width: &Width,
    structs: &HashMap<u32, &StructType>,
    visiting: &mut HashSet<u32>,
) -> Option<SignalShape> {
    match width {
        Width::Bits(bits) => Some(SignalShape::Bits { width: *bits }),
        Width::Array(len, elem) => {
            let elem_shape = width_to_signal_shape(elem, structs, visiting)?;
            Some(SignalShape::Array {
                len: *len,
                elem: Box::new(elem_shape),
            })
        }
        Width::Struct(id) => {
            if !visiting.insert(*id) {
                return None;
            }
            let structure = structs.get(id)?;
            let fields = structure
                .members
                .iter()
                .map(|member| {
                    let shape = width_to_signal_shape(&member.width, structs, visiting)?;
                    Some(StructFieldShape {
                        name: member.name.clone(),
                        shape,
                    })
                })
                .collect::<Option<Vec<_>>>();
            visiting.remove(id);
            Some(SignalShape::Struct { fields: fields? })
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}

fn width_to_dims(
    width: &Width,
    structs: &HashMap<u32, &StructType>,
    visiting: &mut HashSet<u32>,
) -> Option<Vec<u32>> {
    match width {
        Width::Bits(n) if *n > 0 => Some(vec![*n]),
        Width::Array(len, elem) if *len > 0 => {
            let mut inner = width_to_dims(elem, structs, visiting)?;
            let mut dims = Vec::with_capacity(1 + inner.len());
            dims.push(*len);
            dims.append(&mut inner);
            Some(dims)
        }
        Width::Struct(id) => {
            if !visiting.insert(*id) {
                return None;
            }
            let st = structs.get(id)?;
            let mut total = 0u32;
            for member in &st.members {
                let Some(m_dims) = width_to_dims(&member.width, structs, visiting) else {
                    visiting.remove(id);
                    return None;
                };
                let Some(m_bits) = m_dims.into_iter().try_fold(1u32, u32::checked_mul) else {
                    visiting.remove(id);
                    return None;
                };
                let Some(next) = total.checked_add(m_bits) else {
                    visiting.remove(id);
                    return None;
                };
                total = next;
            }
            visiting.remove(id);
            (total > 0).then_some(vec![total])
        }
        _ => None,
    }
}

fn has_struct_or_array(shape: &SignalShape) -> bool {
    matches!(
        shape,
        SignalShape::Struct { .. } | SignalShape::Array { .. }
    )
}

pub(super) fn module_signals(
    types: &ModuleTypes,
    signal_widths: &HashMap<String, Width>,
    structs: &HashMap<u32, &StructType>,
) -> Vec<SignalName> {
    use lucid_analysis::SignalKind;
    let mut result = types
        .declarations
        .iter()
        .map(|declaration| {
            let mut visiting = HashSet::new();
            let shape = signal_widths
                .get(&declaration.name)
                .and_then(|w| width_to_signal_shape(w, structs, &mut visiting))
                .or_else(|| {
                    visiting.clear();
                    width_to_signal_shape(&declaration.width, structs, &mut visiting)
                })
                .filter(has_struct_or_array);
            visiting.clear();
            let dims = signal_widths
                .get(&declaration.name)
                .and_then(|w| width_to_dims(w, structs, &mut visiting))
                .or_else(|| {
                    visiting.clear();
                    width_to_dims(&declaration.width, structs, &mut visiting)
                })
                .unwrap_or_default();
            SignalName {
                lucid_name: declaration.name.clone(),
                sv_name: match (declaration.kind, declaration.name.split_once('.')) {
                    (SignalKind::DffD | SignalKind::DffQ, Some((dff, field))) => {
                        dff_name(dff, field)
                    }
                    (
                        SignalKind::InstanceInput
                        | SignalKind::InstanceOutput
                        | SignalKind::InstanceInOut,
                        Some((instance, port)),
                    ) => instance_port_name(instance, port),
                    _ => signal_name(
                        &declaration
                            .name
                            .split('.')
                            .map(str::to_owned)
                            .collect::<Vec<_>>(),
                    ),
                },
                kind: format!("{:?}", declaration.kind),
                start: declaration.start,
                end: declaration.end,
                shape,
                dims,
                signed: declaration.signed,
            }
        })
        .collect::<Vec<_>>();
    result.sort_by_key(|signal| (signal.start, signal.end, signal.lucid_name.clone()));
    result.dedup_by(|left, right| {
        left.start == right.start && left.end == right.end && left.lucid_name == right.lucid_name
    });
    result
}

pub(super) fn module_instances(
    module: &ast::Module,
    module_names: &HashMap<String, String>,
) -> Vec<InstanceName> {
    let Some(body) = module.body() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    for inst in body
        .syntax()
        .descendants()
        .filter_map(ast::ModuleInst::cast)
    {
        let Some(mod_name_node) = inst.module_name() else {
            continue;
        };
        let lucid_module = mod_name_node.text();
        if lucid_module.is_empty() {
            continue;
        }
        let Some(inst_name_node) = inst.name() else {
            continue;
        };
        let lucid_name = inst_name_node.text();
        if lucid_name.is_empty() {
            continue;
        }
        let range = inst_name_node.syntax().text_range();
        let sv_module = module_names
            .get(&lucid_module)
            .cloned()
            .unwrap_or_else(|| lucid_module.clone());
        let sv_name = signal_name(std::slice::from_ref(&lucid_name));
        let array_dims = inst.array_sizes().count();
        result.push(InstanceName {
            lucid_name,
            sv_name,
            lucid_module,
            sv_module,
            array_dims,
            start: u32::from(range.start()),
            end: u32::from(range.end()),
        });
    }
    result.sort_by_key(|inst| (inst.start, inst.end, inst.lucid_name.clone()));
    result.dedup_by(|left, right| {
        left.start == right.start && left.end == right.end && left.lucid_name == right.lucid_name
    });
    result
}

pub(super) fn module_timing_constraints(module: &ast::Module) -> Vec<ModuleTimingConstraint> {
    let mut dffs = HashSet::new();
    let mut instances = HashSet::new();
    let mut ports = HashSet::new();
    let mut constraints = Vec::new();

    if let Some(port_list) = module.port_list() {
        for port in port_list.ports() {
            if let Some(name) = port.name() {
                ports.insert(name.text());
            }
        }
    }

    if let Some(body) = module.body() {
        for node in body.syntax().descendants() {
            if let Some(dff) = ast::DffDec::cast(node.clone())
                && let Some(name) = dff.name()
            {
                let lucid_name = name.text();
                let is_async = dff
                    .attributes()
                    .any(|attr| matches!(attr.parse_timing(), Ok(ast::TimingAttribute::AsyncReg)));
                if is_async {
                    constraints.push(ModuleTimingConstraint::AsyncReg {
                        endpoint: TimingEndpoint::Register {
                            sv_name: dff_name(&lucid_name, "q"),
                            indices: Vec::new(),
                        },
                    });
                }
                dffs.insert(lucid_name);
            } else if let Some(inst) = ast::ModuleInst::cast(node)
                && let Some(name) = inst.name()
            {
                let lucid_name = name.text();
                let is_async = inst
                    .attributes()
                    .any(|attr| matches!(attr.parse_timing(), Ok(ast::TimingAttribute::AsyncReg)));
                if is_async {
                    constraints.push(ModuleTimingConstraint::AsyncReg {
                        endpoint: TimingEndpoint::Instance {
                            sv_name: signal_name(std::slice::from_ref(&lucid_name)),
                            indices: Vec::new(),
                        },
                    });
                }
                instances.insert(lucid_name);
            }
        }
    }

    let resolve = |ep: &ast::AttrEndpoint| -> Option<TimingEndpoint> {
        if dffs.contains(&ep.name) {
            Some(TimingEndpoint::Register {
                sv_name: dff_name(&ep.name, "q"),
                indices: ep.indices.clone(),
            })
        } else if instances.contains(&ep.name) {
            Some(TimingEndpoint::Instance {
                sv_name: signal_name(std::slice::from_ref(&ep.name)),
                indices: ep.indices.clone(),
            })
        } else if ports.contains(&ep.name) {
            Some(TimingEndpoint::Port {
                sv_name: signal_name(std::slice::from_ref(&ep.name)),
                indices: ep.indices.clone(),
            })
        } else {
            None
        }
    };

    for attr in module.attributes() {
        match attr.parse_timing() {
            Ok(ast::TimingAttribute::CdcMaxDelay { from, to, max_ps }) => {
                if let (Some(from), Some(to)) = (resolve(&from), resolve(&to)) {
                    constraints.push(ModuleTimingConstraint::CdcMaxDelay { from, to, max_ps });
                }
            }
            Ok(ast::TimingAttribute::FalsePath { from, to }) => {
                if let (Some(from), Some(to)) = (resolve(&from), resolve(&to)) {
                    constraints.push(ModuleTimingConstraint::FalsePath { from, to });
                }
            }
            _ => {}
        }
    }

    constraints
}

pub(super) fn instance_port_types<'db>(
    db: &'db dyn Db,
    module: &ast::Module,
    modules: &[(String, ModuleRef<'db>)],
    struct_types: &HashMap<String, String>,
    global_names: &HashSet<String>,
) -> HashMap<String, String> {
    let mut result = HashMap::new();
    for instance in module
        .syntax()
        .descendants()
        .filter_map(ast::ModuleInst::cast)
    {
        let Some(module_name) = instance.module_name().map(|name| name.text()) else {
            continue;
        };
        let Some(instance_name) = instance.name().map(|name| name.text()) else {
            continue;
        };
        let Some(ModuleRef::Lucid(child)) = modules
            .iter()
            .find(|(name, _)| name == &module_name)
            .map(|(_, module)| module)
        else {
            continue;
        };
        if let Some(child_module) = find_ast_module(db, child.file(db), &module_name) {
            let Some(ports) = child_module.port_list() else {
                continue;
            };
            for port in ports.ports() {
                let Some(name) = port.name().map(|name| name.text()) else {
                    continue;
                };
                let Some(struct_type) = port.width().and_then(|width| width.struct_type()) else {
                    continue;
                };
                let Some(sv_type) =
                    resolve_struct_sv_type(&struct_type, global_names, struct_types, None)
                else {
                    continue;
                };
                result.insert(format!("{instance_name}.{name}"), sv_type);
            }
        } else if let Some(hls_module) =
            super::find_ast_hls_module(db, child.file(db), &module_name)
        {
            let Some(ports) = hls_module.port_list() else {
                continue;
            };
            for port in ports.ports() {
                if port.is_mem() {
                    continue;
                }
                let Some(name) = port.name().map(|name| name.text()) else {
                    continue;
                };
                let Some(struct_type) = port.width().and_then(|width| width.struct_type()) else {
                    continue;
                };
                let Some(sv_type) =
                    resolve_struct_sv_type(&struct_type, global_names, struct_types, None)
                else {
                    continue;
                };
                result.insert(format!("{instance_name}.{name}"), sv_type);
            }
        }
    }
    result
}

impl<'ctx, 'a> Translator<'ctx, 'a> {
    pub(super) fn module(&mut self, module: &ast::Module) -> String {
        let body = module.body();
        self.state.signal_widths = self
            .state
            .types
            .declarations
            .iter()
            .filter(|declaration| declaration.kind != lucid_analysis::SignalKind::Temporary)
            .map(|declaration| (declaration.name.clone(), declaration.width.clone()))
            .collect();
        if let Some(body) = &body {
            for node in body.syntax().descendants() {
                if let Some(dff) = ast::DffDec::cast(node.clone())
                    && let Some(name) = dff.name()
                {
                    self.state.dffs.insert(name.text());
                } else if let Some(instance) = ast::ModuleInst::cast(node.clone())
                    && let Some(name) = instance.name()
                {
                    self.state.instances.insert(name.text());
                } else if let Some(enum_dec) = ast::EnumDec::cast(node)
                    && let Some(name) = enum_dec.name()
                {
                    self.state.local_enums.insert(name.text());
                }
            }
            let consts: Vec<_> = body
                .stats()
                .filter_map(|stat| match stat {
                    ast::Stat::Const(constant) => {
                        Some((constant.name()?.text(), constant.value()?))
                    }
                    _ => None,
                })
                .collect();
            loop {
                let mut changed = false;
                for (name, value) in &consts {
                    if !self.state.const_radices.contains_key(name)
                        && let Some(radix) = self.expression_radix(value)
                    {
                        self.state.const_radices.insert(name.clone(), radix);
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        self.collect_symbolic_dimensions(module);
        self.collect_struct_widths(module);
        self.state.struct_array_widths = self
            .state
            .signal_widths
            .iter()
            .filter_map(|(name, width)| {
                self.struct_array_size(name, width)
                    .map(|size| (name.clone(), size))
            })
            .collect();
        self.state.flattened_signals = self
            .state
            .struct_array_widths
            .keys()
            .filter(|name| {
                name.split('.')
                    .next()
                    .is_none_or(|root| !self.state.instances.contains(root))
            })
            .flat_map(|name| {
                let mut names = vec![name.clone()];
                let root = strip_dff_suffix(name);
                if root != name {
                    names.push(root.to_owned());
                }
                names
            })
            .collect();
        let mut output = String::new();
        output.push_str(&format!("module {}", self.state.sv_module));
        // Importing in the header makes global types and constants visible to ports and params.
        if !self.ctx.global_names.is_empty() {
            output.push_str(" import lucid_globals::*;");
        }
        let params = module
            .param_list()
            .map(|parameters| parameters.params().collect::<Vec<_>>())
            .unwrap_or_default();
        if !self.state.monomorphized && !params.is_empty() {
            output.push_str(" #(\n");
            for (index, parameter) in params.iter().enumerate() {
                let name = parameter
                    .name()
                    .map(|name| self.param_sv(&name.text()))
                    .unwrap_or_else(|| "L_missing".to_owned());
                let default = parameter
                    .default()
                    .and_then(|default| default.expr())
                    .map(|expression| self.parameter_default_value(&expression))
                    .unwrap_or_else(|| "0".to_owned());
                output.push_str(&format!(
                    "    parameter {name} = {default}{}\n",
                    comma_suffix(index, params.len())
                ));
            }
            output.push(')');
        }
        output.push_str(" (\n");
        let ports = module
            .port_list()
            .map(|ports| ports.ports().collect::<Vec<_>>())
            .unwrap_or_default();
        for (index, port) in ports.iter().enumerate() {
            let name = port.name().map(|name| name.text()).unwrap_or_default();
            let direction = port
                .direction()
                .and_then(|direction| direction.token())
                .map(|token| token.text().to_owned())
                .unwrap_or_else(|| "inout".to_owned());
            let ty = self.declaration_type_named(&name, port.width(), port.is_signed());
            let ty = if direction == "inout" {
                ty.replacen("logic", "wire", 1)
            } else {
                ty
            };
            output.push_str(&format!(
                "    {direction} {ty} {}{}\n",
                signal_name(&[name]),
                comma_suffix(index, ports.len())
            ));
        }
        output.push_str(");\n");
        if let Some(body) = &body {
            for structure in body.stats().filter_map(|stat| match stat {
                ast::Stat::Struct(structure) => Some(structure),
                _ => None,
            }) {
                self.struct_declaration(&mut output, &structure);
            }
        }

        let mut sections = ModuleSections::default();
        if let Some(body) = &body {
            for stat in body.stats() {
                self.declaration_or_behavior(&mut sections, stat);
            }
        }

        for port in &ports {
            let Some(name) = port.name().map(|name| name.text()) else {
                continue;
            };
            if !port
                .direction()
                .and_then(|direction| direction.token())
                .is_some_and(|token| token.text() == "inout")
                || self.state.bound_inouts.contains(&name)
            {
                continue;
            }
            let ty = self.declaration_type_named(&name, port.width(), port.is_signed());
            let sv_name = signal_name(std::slice::from_ref(&name));
            output.push_str(&format!(
                "    {ty} IO_{name};\n    assign {sv_name} = IO_{name};\n"
            ));
        }
        output.push_str(&sections.declarations);
        output.push_str(&sections.instance_declarations);
        let mut written_inouts: Vec<_> =
            self.state.written_external_inouts.iter().cloned().collect();
        written_inouts.sort();
        for net in written_inouts {
            if let Some(driver_decl) = self.state.external_inout_nets.get(&net) {
                output.push_str(driver_decl);
            }
        }
        output.push_str(&sections.instances);
        output.push_str(&sections.assigns);
        output.push_str(&sections.always);
        self.sequential_blocks(&mut output);
        self.reverse_functions(&mut output);
        output.push_str("endmodule\n");
        output
    }

    fn collect_symbolic_dimensions(&mut self, module: &ast::Module) {
        let mut declarations = Vec::new();
        if let Some(ports) = module.port_list() {
            declarations.extend(
                ports
                    .ports()
                    .filter_map(|port| Some((port.name()?.text(), port.width()))),
            );
        }
        if let Some(body) = module.body() {
            for stat in body.stats() {
                match stat {
                    ast::Stat::Sig(signal) => {
                        if let Some(name) = signal.name() {
                            declarations.push((name.text(), signal.width()));
                        }
                    }
                    ast::Stat::Dff(dff) => {
                        if let Some(name) = dff.name() {
                            declarations.push((name.text(), dff.width()));
                        }
                    }
                    ast::Stat::AssignBlock(block) => {
                        for node in block.syntax().descendants() {
                            if let Some(dff) = ast::DffDec::cast(node)
                                && let Some(name) = dff.name()
                            {
                                declarations.push((name.text(), dff.width()));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for (name, width) in declarations {
            let Some(width) = width else {
                continue;
            };
            let sizes = width.array_sizes().collect::<Vec<_>>();
            let dimensions = sizes
                .into_iter()
                .filter_map(|dimension| dimension.expr())
                .map(|expression| self.dimension_value(&expression))
                .collect::<Vec<_>>();
            if !dimensions.is_empty() {
                self.state
                    .symbolic_dimensions
                    .entry(name)
                    .or_insert(dimensions);
            }
        }
    }

    fn collect_struct_widths(&mut self, module: &ast::Module) {
        let mut declarations = Vec::new();
        if let Some(ports) = module.port_list() {
            declarations.extend(
                ports
                    .ports()
                    .filter_map(|port| Some((port.name()?.text(), port.width()?, false))),
            );
        }
        if let Some(body) = module.body() {
            for stat in body.stats() {
                match stat {
                    ast::Stat::Sig(signal) => {
                        if let (Some(name), Some(width)) = (signal.name(), signal.width()) {
                            declarations.push((name.text(), width, false));
                        }
                    }
                    ast::Stat::Dff(dff) => {
                        if let (Some(name), Some(width)) = (dff.name(), dff.width()) {
                            declarations.push((name.text(), width, true));
                        }
                    }
                    ast::Stat::AssignBlock(block) => {
                        for node in block.syntax().descendants() {
                            if let Some(dff) = ast::DffDec::cast(node)
                                && let (Some(name), Some(width)) = (dff.name(), dff.width())
                            {
                                declarations.push((name.text(), width, true));
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        for (name, width, dff) in declarations {
            let Some(struct_type) = width.struct_type() else {
                continue;
            };
            let names = struct_type
                .names()
                .map(|name| name.text())
                .collect::<Vec<_>>();
            let Some(short_name) = names.last() else {
                continue;
            };
            let qualified_name = names.join(".");
            let structure = if names.len() == 1 {
                self.state
                    .types
                    .structs
                    .iter()
                    .find(|structure| structure.name == *short_name)
                    .or_else(|| {
                        self.ctx
                            .struct_layouts
                            .values()
                            .find(|structure| structure.name == qualified_name)
                    })
                    .or_else(|| {
                        self.ctx
                            .struct_layouts
                            .values()
                            .find(|structure| structure.name == *short_name)
                    })
            } else {
                self.ctx
                    .struct_layouts
                    .values()
                    .find(|structure| structure.name == qualified_name)
                    .or_else(|| {
                        self.state
                            .types
                            .structs
                            .iter()
                            .find(|structure| structure.name == qualified_name)
                    })
                    .or_else(|| {
                        self.ctx
                            .struct_layouts
                            .values()
                            .find(|structure| structure.name == *short_name)
                    })
            };
            let Some(structure) = structure else {
                continue;
            };
            let struct_id = structure.id;
            let dimensions = width
                .array_sizes()
                .filter_map(|dimension| dimension.expr())
                .collect::<Vec<_>>();
            let mut shape = Width::Struct(struct_id);
            for dimension in dimensions.into_iter().rev() {
                let size = self
                    .expression_info(&dimension)
                    .and_then(|info| info.info.value.integer())
                    .and_then(|value| value.to_u32());
                shape = match size {
                    Some(size) => Width::Array(size, Box::new(shape)),
                    None => Width::UnknownArray(Box::new(shape)),
                };
            }
            self.state.signal_widths.insert(name.clone(), shape.clone());
            if dff {
                self.state
                    .signal_widths
                    .insert(format!("{name}.d"), shape.clone());
                self.state.signal_widths.insert(format!("{name}.q"), shape);
            }
        }
    }

    fn reverse_functions(&self, output: &mut String) {
        for ((count, element_width), name) in &self.state.reverse_functions {
            let width = format!("({count}) * ({element_width})");
            output.push_str(&format!(
                "    function automatic logic [({width})-1:0] {name}(input logic [({width})-1:0] value);\n"
            ));
            output.push_str("        integer i;\n        begin\n");
            output.push_str(&format!(
                "            for (i = 0; i < ({count}); i = i + 1)\n                {name}[i * ({element_width}) +: ({element_width})] = value[((({count}) - 1 - i) * ({element_width})) +: ({element_width})];\n"
            ));
            output.push_str("        end\n    endfunction\n");
        }
    }

    fn declaration_or_behavior(&mut self, sections: &mut ModuleSections, stat: ast::Stat) {
        match stat {
            ast::Stat::Sig(signal) => {
                let name = signal.name().map(|name| name.text()).unwrap_or_default();
                let ty = self.declaration_type_named(&name, signal.width(), signal.is_signed());
                let sv_name = signal_name(&[name]);
                sections
                    .declarations
                    .push_str(&format!("    {ty} {sv_name};\n"));
                if let Some(initializer) = signal.init() {
                    let target_ctx = self.sig_dec_width_context(&signal);
                    let value = self.expression_in_context(&initializer, &target_ctx);
                    sections
                        .assigns
                        .push_str(&format!("    assign {sv_name} = {value};\n"));
                }
            }
            ast::Stat::Const(constant) => {
                let name = constant.name().map(|name| name.text()).unwrap_or_default();
                let value = constant
                    .value()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let ty = self
                    .state
                    .struct_array_widths
                    .get(&name)
                    .filter(|_| self.state.flattened_signals.contains(&name))
                    .map(|width| format!("logic [({width})-1:0] "))
                    .or_else(|| {
                        constant
                            .value()
                            .and_then(|value| self.expression_info(&value))
                            .map(|info| info.info.width())
                            .and_then(|width| self.localparam_type(&width))
                    })
                    .unwrap_or_default();
                push_localparam(
                    &mut sections.declarations,
                    &ty,
                    &signal_name(&[name]),
                    &value,
                );
            }
            ast::Stat::Enum(enum_dec) => {
                let name = enum_dec.name().map(|name| name.text()).unwrap_or_default();
                let width = enum_bit_width(enum_dec.variants().count());
                for (index, variant) in enum_dec.variants().enumerate() {
                    sections.declarations.push_str(&format!(
                        "    localparam logic [{}:0] {} = {width}'d{index};\n",
                        width - 1,
                        enum_member_name(&name, &variant.text())
                    ));
                }
            }
            ast::Stat::Dff(dff) => {
                self.dff(sections, &dff, &Connections::new(), &Connections::new());
            }
            ast::Stat::Always(always) => self.always_block(sections, &always),
            ast::Stat::ModuleInst(instance) => {
                self.instance(
                    sections,
                    &instance,
                    &Connections::new(),
                    &Connections::new(),
                );
            }
            ast::Stat::AssignBlock(block) => {
                self.assign_block(sections, &block, &Connections::new(), &Connections::new())
            }
            ast::Stat::Struct(_) => {}
        }
    }

    fn struct_declaration(&mut self, output: &mut String, structure: &ast::StructDec) {
        let name = structure.name().map(|name| name.text()).unwrap_or_default();
        let sv_name = self
            .state
            .struct_types
            .get(&name)
            .cloned()
            .unwrap_or_else(|| format!("T_{name}"));
        self.struct_declaration_as(output, structure, &sv_name);
    }

    pub(super) fn struct_declaration_as(
        &mut self,
        output: &mut String,
        structure: &ast::StructDec,
        sv_name: &str,
    ) {
        output.push_str("typedef struct packed {\n");
        for member in structure.members() {
            let member_name =
                crate::names::legal_name(member.name().map(|name| name.text()).unwrap_or_default());
            let signed = member.is_signed() || member.float_type().is_some();
            let ty = if let Some(ft) = member.float_type().and_then(|ft| ft.kind()) {
                let bits = u32::from(ft.exp_bits()) + u32::from(ft.mant_bits()) + 1;
                let (base, mut dims) = self.declaration_parts(member.width(), signed);
                dims.push(super::packed_dimension(&bits.to_string()));
                format!("{base}{}", super::spaced(&dims.concat()))
            } else if let Some(ft) = member.fixed_type() {
                let int_b = ft
                    .int_bits()
                    .map(|e| self.dimension_value(&e))
                    .unwrap_or_else(|| "0".to_owned());
                let frac_b = ft
                    .frac_bits()
                    .map(|e| self.dimension_value(&e))
                    .unwrap_or_else(|| "0".to_owned());
                let total = format!("({int_b}) + ({frac_b})");
                let (base, mut dims) = self.declaration_parts(member.width(), signed);
                dims.push(super::packed_dimension(&total));
                format!("{base}{}", super::spaced(&dims.concat()))
            } else {
                self.declaration_type(member.width(), signed)
            };
            output.push_str(&format!("    {ty} {member_name};\n"));
        }
        output.push_str(&format!("}} {sv_name};\n\n"));
    }

    pub(super) fn dff(
        &mut self,
        sections: &mut ModuleSections,
        dff: &ast::DffDec,
        inherited_params: &Connections,
        inherited_ports: &Connections,
    ) {
        let name = dff.name().map(|name| name.text()).unwrap_or_default();
        let ty = self.declaration_type_named(&name, dff.width(), dff.is_signed());
        let q = dff_name(&name, "q");
        let d = dff_name(&name, "d");
        let (params, ports) = self.collect_connections(
            dff.inst_cons()
                .map(|connections| connections.connections().collect())
                .unwrap_or_default(),
            inherited_params,
            inherited_ports,
        );
        let init = params
            .get("INIT")
            .map(|connection| {
                if let Some(expr) = &connection.expr {
                    let concrete =
                        self.state
                            .signal_widths
                            .get(&name)
                            .and_then(|width| match width {
                                Width::Bits(bits) if *bits > 0 => Some(*bits),
                                _ => None,
                            });
                    let symbolic = self
                        .state
                        .symbolic_dimensions
                        .get(&name)
                        .and_then(|dims| (dims.len() == 1).then(|| dims[0].clone()));
                    if let Some(widened) =
                        self.try_format_xz_widened_expr(expr, concrete, symbolic.as_deref(), true)
                    {
                        return widened;
                    }
                }
                self.connection_value(connection, "INIT", true, SignalMode::Read)
            })
            .unwrap_or_else(|| "'0".to_owned());
        let is_async_reg = dff
            .attributes()
            .any(|attr| matches!(attr.parse_timing(), Ok(ast::TimingAttribute::AsyncReg)));
        if is_async_reg {
            sections.declarations.push_str(&format!(
                "    {ty} {d};\n    (* ASYNC_REG = \"TRUE\" *) {ty} {q} = {init};\n"
            ));
        } else {
            sections
                .declarations
                .push_str(&format!("    {ty} {d}, {q} = {init};\n"));
        }
        let Some(clock) = ports
            .get("clk")
            .map(|connection| self.connection_value(connection, "clk", false, SignalMode::Read))
        else {
            self.unsupported(
                dff.syntax().text_range(),
                "A dff without a clock cannot be translated",
            );
            return;
        };
        let async_reset = ports
            .get("arst")
            .map(|connection| self.connection_value(connection, "arst", false, SignalMode::Read));
        let reset = async_reset.clone().or_else(|| {
            ports
                .get("rst")
                .map(|connection| self.connection_value(connection, "rst", false, SignalMode::Read))
        });
        self.state.sequential.push(SequentialDff {
            clock,
            reset,
            async_reset: async_reset.is_some(),
            q,
            d,
            init,
        });
    }

    fn sequential_blocks(&self, output: &mut String) {
        let mut groups: Vec<(&str, Option<&str>, bool, Vec<&SequentialDff>)> = Vec::new();
        for dff in &self.state.sequential {
            if let Some(group) = groups.iter_mut().find(|group| {
                group.0 == dff.clock
                    && group.1 == dff.reset.as_deref()
                    && group.2 == dff.async_reset
            }) {
                group.3.push(dff);
            } else {
                groups.push((&dff.clock, dff.reset.as_deref(), dff.async_reset, vec![dff]));
            }
        }
        for (clock, reset, async_reset, dffs) in groups {
            match (reset, async_reset) {
                (Some(reset), true) => output.push_str(&format!(
                    "    always_ff @(posedge {clock} or posedge {reset}) begin\n"
                )),
                _ => output.push_str(&format!("    always_ff @(posedge {clock}) begin\n")),
            }
            if let Some(reset) = reset {
                output.push_str(&format!("        if ({reset}) begin\n"));
                for dff in &dffs {
                    output.push_str(&format!("            {} <= {};\n", dff.q, dff.init));
                }
                output.push_str("        end else begin\n");
                for dff in &dffs {
                    output.push_str(&format!("            {} <= {};\n", dff.q, dff.d));
                }
                output.push_str("        end\n");
            } else {
                for dff in &dffs {
                    output.push_str(&format!("        {} <= {};\n", dff.q, dff.d));
                }
            }
            output.push_str("    end\n");
        }
    }
}
