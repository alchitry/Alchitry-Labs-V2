use std::collections::{BTreeMap, HashMap, HashSet};

use lucid_analysis::{
    ModuleRef, ModuleTypes, ParamEnv, module_types_in_with_sim, module_types_with_sim,
    value::{Value, Width},
};
use lucid_syntax::ast;

use crate::{
    monomorphize::ModuleTranslationKind,
    names::{
        instance_parameter_name, instance_port_name, module_name, parameter_name, signal_name,
    },
};

use super::{
    Translator, comma_suffix,
    expr::{SignalMode, value_literal},
    find_ast_module,
    module::ModuleSections,
    packed_dimension, push_localparam, spaced,
    types::{product_expression, replace_words, width_dimensions},
};

#[derive(Clone)]
pub(super) struct Connection {
    /// `None` is the `.name` shorthand that connects the same-named parent signal.
    pub(super) expr: Option<ast::Expr>,
    /// Declared in the instance's own connection list rather than an enclosing block.
    pub(super) local: bool,
}

pub(super) type Connections = BTreeMap<String, Connection>;

struct ChildPort {
    name: String,
    direction: lucid_analysis::Direction,
    base: String,
    dims: Vec<String>,
    unpacked_dims: Vec<String>,
    flat_width: Option<String>,
    sv_dims_default_only: bool,
}

enum ChildModule<'a> {
    Lucid(ast::Module, &'a ModuleTypes, Option<ParamEnv<'a>>),
    Hls(lucid_analysis::ModuleInterface),
    External(lucid_analysis::ModuleInterface),
}

impl<'ctx, 'a> Translator<'ctx, 'a> {
    fn child_module(&self, name: &str, mono_env: Option<ParamEnv<'a>>) -> Option<ChildModule<'a>> {
        let (_, module_ref) = self.ctx.modules.iter().find(|(module, _)| module == name)?;
        match *module_ref {
            ModuleRef::Lucid(module) => {
                if let Some(ast_module) =
                    find_ast_module(self.ctx.db, module.file(self.ctx.db), name)
                {
                    let types = match mono_env {
                        Some(env) => module_types_in_with_sim(
                            self.ctx.db,
                            self.ctx.project,
                            module,
                            env,
                            self.ctx.options.simulation,
                        ),
                        None => module_types_with_sim(
                            self.ctx.db,
                            self.ctx.project,
                            module,
                            self.ctx.options.simulation,
                        ),
                    };
                    Some(ChildModule::Lucid(ast_module, types, mono_env))
                } else {
                    let env = mono_env.unwrap_or_else(|| {
                        *lucid_analysis::default_env_with_sim(
                            self.ctx.db,
                            self.ctx.project,
                            module,
                            self.ctx.options.simulation,
                        )
                    });
                    let interface = lucid_analysis::module_interface_with_sim(
                        self.ctx.db,
                        self.ctx.project,
                        *module_ref,
                        env,
                        self.ctx.options.simulation,
                    );
                    Some(ChildModule::Hls(interface.clone()))
                }
            }
            ModuleRef::External(module) => {
                Some(ChildModule::External(module.interface(self.ctx.db).clone()))
            }
        }
    }

    fn resolve_external_sv_override(
        &self,
        module: &str,
        inst_start: u32,
        params: &Connections,
    ) -> Option<lucid_analysis::ModuleInterface> {
        if self.ctx.options.external_sv_overrides.is_empty() {
            return None;
        }
        // In a generic (non-monomorphized) Lucid parent, do not substitute a
        // concrete SV interface if any parameter override references a generic
        // parent parameter (its value is only known at instantiation time).
        if !self.state.monomorphized
            && !self.state.param_names.is_empty()
            && params.iter().any(|(pname, conn)| match &conn.expr {
                Some(expr) => expr_references_any_ident(expr, &self.state.param_names),
                None => self.state.param_names.contains(pname),
            })
        {
            return None;
        }
        let elem_params = self.state.external_sv_params.get(&inst_start)?;
        if elem_params.is_empty() {
            return None;
        }
        let mut resolved: Option<&lucid_analysis::ModuleInterface> = None;
        for sv_params in elem_params {
            if sv_params.is_empty() {
                return None;
            }
            let key = (module.to_owned(), sv_params.clone());
            let iface = self.ctx.options.external_sv_overrides.get(&key)?;
            if let Some(prev) = resolved {
                if prev.ports != iface.ports {
                    return None;
                }
            } else {
                resolved = Some(iface);
            }
        }
        resolved.cloned()
    }

    pub(super) fn instance(
        &mut self,
        sections: &mut ModuleSections,
        instance: &ast::ModuleInst,
        inherited_params: &Connections,
        inherited_ports: &Connections,
    ) {
        let module = instance
            .module_name()
            .map(|name| name.text())
            .unwrap_or_default();
        let instance_name = instance.name().map(|name| name.text()).unwrap_or_default();
        let inst_start = instance
            .name()
            .map(|name| u32::from(name.syntax().text_range().start()))
            .unwrap_or_else(|| u32::from(instance.syntax().text_range().start()));
        let child_is_mono = self.ctx.module_kinds.get(&module)
            == Some(&ModuleTranslationKind::Monomorphized)
            && self.state.child_specs.contains_key(&(inst_start, 0));
        let mono_env_0 = child_is_mono
            .then(|| self.state.child_envs.get(&(inst_start, 0)).copied())
            .flatten();

        let Some(mut child) = self.child_module(&module, mono_env_0) else {
            self.unsupported(
                instance.syntax().text_range(),
                "Instances of unknown modules cannot be translated",
            );
            return;
        };
        let (params, ports) = self.collect_connections(
            instance
                .inst_cons()
                .map(|connections| connections.connections().collect())
                .unwrap_or_default(),
            inherited_params,
            inherited_ports,
        );
        if matches!(child, ChildModule::External(_))
            && !params.is_empty()
            && let Some(override_iface) =
                self.resolve_external_sv_override(&module, inst_start, &params)
        {
            child = ChildModule::External(override_iface);
        }
        let sizes = instance
            .array_sizes()
            .filter_map(|size| size.expr())
            .collect::<Vec<_>>();
        let counts = sizes
            .iter()
            .map(|size| self.dimension_value(size))
            .collect::<Vec<_>>();
        let array_dims = counts
            .iter()
            .map(|count| packed_dimension(count))
            .collect::<Vec<_>>();
        let index_names = (0..counts.len())
            .map(|index| format!("idx_{index}_{instance_name}"))
            .collect::<Vec<_>>();
        let index_suffix = index_names
            .iter()
            .map(|index| format!("[{index}]"))
            .collect::<String>();
        let arrayed = !counts.is_empty();

        let mut rename = HashMap::new();
        let mut overrides = Vec::new();
        if !child_is_mono {
            // Parameter values are evaluated in the parent, as Labs does with `_MP_` localparams.
            let child_params: Vec<(String, String, Option<String>)> = match &child {
                ChildModule::Lucid(child_module, _, _) => child_module
                    .param_list()
                    .map(|list| {
                        list.params()
                            .filter_map(|param| {
                                let name = param.name()?.text();
                                Some((name.clone(), parameter_name(&name), None))
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                ChildModule::Hls(_) => Vec::new(),
                ChildModule::External(interface) => interface
                    .params
                    .iter()
                    .map(|param| {
                        (
                            param.name.clone(),
                            param.name.clone(),
                            param.default.as_ref().and_then(value_literal),
                        )
                    })
                    .collect(),
            };
            for (name, sv_name, external_default) in child_params {
                let local_name = instance_parameter_name(&instance_name, &name);
                let connection = params.get(&name);
                let per_instance = arrayed && connection.is_some_and(|connection| connection.local);
                let value = if let Some(connection) = connection {
                    self.connection_value(connection, &name, true, SignalMode::Read)
                } else if let ChildModule::Lucid(child_module, child_types, _) = &child {
                    let default = child_module
                        .param_list()
                        .and_then(|list| {
                            list.params().find(|param| {
                                param.name().is_some_and(|param| param.text() == name)
                            })
                        })
                        .and_then(|param| param.default())
                        .and_then(|default| default.expr());
                    match default {
                        Some(default) => {
                            let mut child_translator =
                                self.derived(child_types, &module, rename.clone());
                            child_translator.expression(&default)
                        }
                        None => "0".to_owned(),
                    }
                } else {
                    external_default.unwrap_or_else(|| "0".to_owned())
                };
                let ty = connection
                    .and_then(|connection| connection.expr.as_ref())
                    .and_then(|expression| self.expression_info(expression))
                    .map(|info| info.info.width())
                    .and_then(|width| self.localparam_type(&width))
                    .unwrap_or_default();
                push_localparam(
                    &mut sections.instance_declarations,
                    &ty,
                    &local_name,
                    &value,
                );
                rename.insert(name.clone(), local_name.clone());
                if connection.is_some() || matches!(child, ChildModule::Lucid(..)) {
                    overrides.push((
                        sv_name,
                        if per_instance {
                            format!("{local_name}{index_suffix}")
                        } else {
                            local_name
                        },
                    ));
                }
            }
        }

        let child_ports = self.child_ports(&child, &module, &instance_name, &rename, &counts);

        // Check if this is a heterogeneous monomorphized instance array (elements
        // resolve to different monomorphized SV modules -> unroll cleanly).
        let unrolled_specs: Option<(Vec<usize>, Vec<String>)> = if child_is_mono && arrayed {
            counts
                .iter()
                .map(|c| c.trim().parse::<usize>().ok())
                .collect::<Option<Vec<usize>>>()
                .and_then(|parsed_counts| {
                    let total = parsed_counts.iter().copied().product::<usize>();
                    let specs: Vec<String> = (0..total)
                        .map(|k| {
                            self.state
                                .child_specs
                                .get(&(inst_start, k))
                                .or_else(|| self.state.child_specs.get(&(inst_start, 0)))
                                .cloned()
                                .unwrap_or_else(|| module_name(&module))
                        })
                        .collect();
                    let heterogeneous = specs.windows(2).any(|w| w[0] != w[1]);
                    heterogeneous.then_some((parsed_counts, specs))
                })
        } else {
            None
        };

        // Pre-declare instance nets and assigns; record how each port connects to each element.
        enum PortBinding {
            Direct(String),
            IndexedNet { net: String, port_idx: usize },
            IndexedInout { base: String },
        }
        let mut port_bindings = Vec::with_capacity(child_ports.len());
        for (port_idx, port) in child_ports.iter().enumerate() {
            let net = instance_port_name(&instance_name, &port.name);
            let is_unpacked_external = !port.unpacked_dims.is_empty();
            let unpacked_specs: Vec<UnpackedDimSpec> = if is_unpacked_external {
                port.unpacked_dims
                    .iter()
                    .map(|dim| parse_unpacked_dim_spec(dim))
                    .collect()
            } else {
                Vec::new()
            };
            let unpacked_as_packed_dims: Vec<String> = unpacked_specs
                .iter()
                .map(|spec| packed_dimension(&spec.count_expr))
                .collect();
            let packed_dims = if port.flat_width.is_some() {
                port.dims.iter().cloned().collect::<String>()
            } else if is_unpacked_external {
                array_dims
                    .iter()
                    .chain(unpacked_as_packed_dims.iter())
                    .chain(port.dims.iter())
                    .cloned()
                    .collect::<String>()
            } else {
                array_dims
                    .iter()
                    .chain(port.dims.iter())
                    .cloned()
                    .collect::<String>()
            };
            let net_declaration = format!("    {}{} {net};\n", port.base, spaced(&packed_dims));
            let needs_net = match ports.get(&port.name) {
                None => true,
                Some(connection) if arrayed && connection.local => {
                    port.direction != lucid_analysis::Direction::InOut
                }
                Some(_) => is_unpacked_external,
            };
            if needs_net
                && matches!(child, ChildModule::External(_))
                && !params.is_empty()
                && port.sv_dims_default_only
            {
                self.unsupported(
                    instance.syntax().text_range(),
                    &format!(
                        "Cannot determine SystemVerilog port '{}' width for overridden external module '{}' because it depends on a module localparam or parameter-dependent typedef",
                        port.name, module
                    ),
                );
            }
            if is_unpacked_external && port.direction == lucid_analysis::Direction::InOut {
                self.unsupported(
                    instance.syntax().text_range(),
                    &format!(
                        "Cannot connect Lucid packed signals to unpacked SystemVerilog inout port '{}' on external module '{}'",
                        port.name, module
                    ),
                );
            }
            let binding = match ports.get(&port.name) {
                None => {
                    sections.instance_declarations.push_str(&net_declaration);
                    if is_unpacked_external {
                        let sv_net = format!("U_{net}");
                        let sv_packed = port.dims.iter().cloned().collect::<String>();
                        let sv_unpacked = array_dims
                            .iter()
                            .chain(port.unpacked_dims.iter())
                            .cloned()
                            .collect::<String>();
                        sections.instance_declarations.push_str(&format!(
                            "    {}{} {sv_net}{};\n",
                            port.base,
                            spaced(&sv_packed),
                            spaced(&sv_unpacked)
                        ));
                        emit_unpacked_port_bridge(
                            sections,
                            &net,
                            &sv_net,
                            port.direction,
                            if arrayed { &counts } else { &[] },
                            &unpacked_specs,
                        );
                        if arrayed {
                            PortBinding::IndexedNet {
                                net: sv_net,
                                port_idx,
                            }
                        } else {
                            PortBinding::Direct(sv_net)
                        }
                    } else {
                        if matches!(child, ChildModule::External(_))
                            && port.direction == lucid_analysis::Direction::InOut
                        {
                            let driver_base = port.base.replacen("wire", "logic", 1);
                            let driver_decl = format!(
                                "    {driver_base}{} IO_{net};\n    assign {net} = IO_{net};\n",
                                spaced(&packed_dims),
                            );
                            self.state
                                .external_inout_nets
                                .insert(net.clone(), driver_decl);
                        }
                        if arrayed {
                            PortBinding::IndexedNet { net, port_idx }
                        } else {
                            PortBinding::Direct(net)
                        }
                    }
                }
                Some(connection) if arrayed && connection.local => match port.direction {
                    lucid_analysis::Direction::InOut => {
                        let root_name = connection
                            .expr
                            .as_ref()
                            .and_then(|expr| match expr {
                                ast::Expr::Signal(signal) => {
                                    signal.names().next().map(|name| name.text())
                                }
                                _ => None,
                            })
                            .unwrap_or_else(|| port.name.clone());
                        self.state.bound_inouts.insert(root_name);
                        PortBinding::IndexedInout {
                            base: self.connection_value(
                                connection,
                                &port.name,
                                false,
                                SignalMode::Raw,
                            ),
                        }
                    }
                    lucid_analysis::Direction::Input => {
                        sections.instance_declarations.push_str(&net_declaration);
                        let value =
                            self.connection_value(connection, &port.name, false, SignalMode::Read);
                        let value_width = connection
                            .expr
                            .as_ref()
                            .and_then(|expression| self.expression_info(expression))
                            .and_then(|info| info.info.value.width().bit_count());
                        let child_width = port
                            .flat_width
                            .as_deref()
                            .and_then(|width| width.trim().parse::<u64>().ok());
                        let copies = counts
                            .iter()
                            .map(|count| count.trim().parse::<u64>().ok())
                            .collect::<Option<Vec<_>>>()
                            .map(|counts| counts.into_iter().product::<u64>());
                        let total_width = child_width
                            .zip(copies)
                            .and_then(|(width, count)| width.checked_mul(count));
                        let value = if value_width == child_width
                            && total_width != value_width
                            && copies.is_some_and(|copies| copies > 1)
                        {
                            format!("{{{}{{{value}}}}}", product_expression(&counts))
                        } else {
                            value
                        };
                        sections
                            .assigns
                            .push_str(&format!("    assign {net} = {value};\n"));
                        if is_unpacked_external {
                            let sv_net = format!("U_{net}");
                            let sv_packed = port.dims.iter().cloned().collect::<String>();
                            let sv_unpacked = array_dims
                                .iter()
                                .chain(port.unpacked_dims.iter())
                                .cloned()
                                .collect::<String>();
                            sections.instance_declarations.push_str(&format!(
                                "    {}{} {sv_net}{};\n",
                                port.base,
                                spaced(&sv_packed),
                                spaced(&sv_unpacked)
                            ));
                            emit_unpacked_port_bridge(
                                sections,
                                &net,
                                &sv_net,
                                port.direction,
                                &counts,
                                &unpacked_specs,
                            );
                            PortBinding::IndexedNet {
                                net: sv_net,
                                port_idx,
                            }
                        } else {
                            PortBinding::IndexedNet { net, port_idx }
                        }
                    }
                    lucid_analysis::Direction::Output => {
                        sections.instance_declarations.push_str(&net_declaration);
                        let target =
                            self.connection_value(connection, &port.name, false, SignalMode::Write);
                        sections
                            .assigns
                            .push_str(&format!("    assign {target} = {net};\n"));
                        if is_unpacked_external {
                            let sv_net = format!("U_{net}");
                            let sv_packed = port.dims.iter().cloned().collect::<String>();
                            let sv_unpacked = array_dims
                                .iter()
                                .chain(port.unpacked_dims.iter())
                                .cloned()
                                .collect::<String>();
                            sections.instance_declarations.push_str(&format!(
                                "    {}{} {sv_net}{};\n",
                                port.base,
                                spaced(&sv_packed),
                                spaced(&sv_unpacked)
                            ));
                            emit_unpacked_port_bridge(
                                sections,
                                &net,
                                &sv_net,
                                port.direction,
                                &counts,
                                &unpacked_specs,
                            );
                            PortBinding::IndexedNet {
                                net: sv_net,
                                port_idx,
                            }
                        } else {
                            PortBinding::IndexedNet { net, port_idx }
                        }
                    }
                },
                Some(connection) => {
                    let mode = match port.direction {
                        lucid_analysis::Direction::Input => SignalMode::Read,
                        lucid_analysis::Direction::Output => SignalMode::Write,
                        lucid_analysis::Direction::InOut => SignalMode::Raw,
                    };
                    let value = self.connection_value(connection, &port.name, false, mode);
                    if port.direction == lucid_analysis::Direction::InOut {
                        let root_name = connection
                            .expr
                            .as_ref()
                            .and_then(|expr| match expr {
                                ast::Expr::Signal(signal) => {
                                    signal.names().next().map(|name| name.text())
                                }
                                _ => None,
                            })
                            .unwrap_or_else(|| port.name.clone());
                        self.state.bound_inouts.insert(root_name);
                        PortBinding::Direct(value)
                    } else if is_unpacked_external {
                        let single_packed: String = unpacked_as_packed_dims
                            .iter()
                            .chain(port.dims.iter())
                            .cloned()
                            .collect();
                        let sv_net = format!("U_{net}");
                        let sv_packed = port.dims.iter().cloned().collect::<String>();
                        let sv_unpacked = port.unpacked_dims.iter().cloned().collect::<String>();
                        sections.instance_declarations.push_str(&format!(
                            "    {}{} {net};\n    {}{} {sv_net}{};\n",
                            port.base,
                            spaced(&single_packed),
                            port.base,
                            spaced(&sv_packed),
                            spaced(&sv_unpacked),
                        ));
                        match port.direction {
                            lucid_analysis::Direction::Input => {
                                sections
                                    .assigns
                                    .push_str(&format!("    assign {net} = {value};\n"));
                            }
                            lucid_analysis::Direction::Output => {
                                sections
                                    .assigns
                                    .push_str(&format!("    assign {value} = {net};\n"));
                            }
                            lucid_analysis::Direction::InOut => {}
                        }
                        emit_unpacked_port_bridge(
                            sections,
                            &net,
                            &sv_net,
                            port.direction,
                            &[],
                            &unpacked_specs,
                        );
                        PortBinding::Direct(sv_net)
                    } else {
                        PortBinding::Direct(value)
                    }
                }
            };
            let port_name = match &child {
                ChildModule::Lucid(..) | ChildModule::Hls(_) => {
                    signal_name(std::slice::from_ref(&port.name))
                }
                ChildModule::External(_) => port.name.clone(),
            };
            port_bindings.push((port_name, binding));
        }

        if let Some((parsed_counts, elem_specs)) = unrolled_specs {
            let indent = "    ";
            for (elem_idx, spec_sv_name) in elem_specs.iter().enumerate() {
                let coords = linear_to_coords(elem_idx, &parsed_counts);
                let coord_strs: Vec<String> = coords.iter().map(usize::to_string).collect();
                let coord_suffix: String = coord_strs.iter().map(|c| format!("[{c}]")).collect();
                let mut elem_connections = Vec::with_capacity(port_bindings.len());
                for (port_name, binding) in &port_bindings {
                    let expr = match binding {
                        PortBinding::Direct(val) => val.clone(),
                        PortBinding::IndexedNet { net, port_idx } => child_net_slice(
                            net,
                            &child_ports[*port_idx],
                            &coord_strs,
                            &counts,
                            &coord_suffix,
                        ),
                        PortBinding::IndexedInout { base } => format!("{base}{coord_suffix}"),
                    };
                    elem_connections.push((port_name.clone(), expr));
                }
                let elem_inst_name =
                    crate::names::legal_name(format!("{instance_name}_{elem_idx}"));
                let mut text = format!("{indent}{spec_sv_name} {elem_inst_name} (\n");
                push_named_connections(&mut text, indent, &elem_connections);
                text.push_str(&format!("{indent});\n"));
                sections.instances.push_str(&text);
            }
            return;
        }

        let mut port_connections = Vec::with_capacity(port_bindings.len());
        for (port_name, binding) in port_bindings {
            let expr = match binding {
                PortBinding::Direct(val) => val,
                PortBinding::IndexedNet { net, port_idx } => child_net_slice(
                    &net,
                    &child_ports[port_idx],
                    &index_names,
                    &counts,
                    &index_suffix,
                ),
                PortBinding::IndexedInout { base } => format!("{base}{index_suffix}"),
            };
            port_connections.push((port_name, expr));
        }

        let indent = "    ".repeat(counts.len() + if arrayed { 2 } else { 1 });
        let mut text = String::new();
        let sv_module = if child_is_mono {
            self.state
                .child_specs
                .get(&(inst_start, 0))
                .cloned()
                .unwrap_or_else(|| module_name(&module))
        } else {
            match &child {
                ChildModule::Lucid(..) | ChildModule::Hls(_) => self
                    .ctx
                    .module_names
                    .get(&module)
                    .cloned()
                    .unwrap_or_else(|| module_name(&module)),
                ChildModule::External(_) => module.clone(),
            }
        };
        text.push_str(&format!("{indent}{sv_module}"));
        if !overrides.is_empty() {
            text.push_str(" #(\n");
            push_named_connections(&mut text, &indent, &overrides);
            text.push_str(&format!("{indent})"));
        }
        text.push_str(&format!(
            " {} (\n",
            signal_name(std::slice::from_ref(&instance_name))
        ));
        push_named_connections(&mut text, &indent, &port_connections);
        text.push_str(&format!("{indent});\n"));

        if arrayed {
            sections.instances.push_str(&format!(
                "    genvar {};\n    generate\n",
                index_names.join(", ")
            ));
            for (depth, (index, count)) in index_names.iter().zip(&counts).enumerate() {
                let padding = "    ".repeat(depth + 2);
                sections.instances.push_str(&format!(
                    "{padding}for ({index} = 0; {index} < {count}; {index} = {index} + 1) begin: forLoop_{index}\n"
                ));
            }
            sections.instances.push_str(&text);
            for depth in (0..counts.len()).rev() {
                sections
                    .instances
                    .push_str(&format!("{}end\n", "    ".repeat(depth + 2)));
            }
            sections.instances.push_str("    endgenerate\n");
        } else {
            sections.instances.push_str(&text);
        }
    }

    fn child_ports(
        &mut self,
        child: &ChildModule<'a>,
        module: &str,
        instance_name: &str,
        rename: &HashMap<String, String>,
        instance_dimensions: &[String],
    ) -> Vec<ChildPort> {
        match child {
            ChildModule::Lucid(child_module, child_types, mono_env) => {
                let mut child_translator = self.derived(child_types, module, rename.clone());
                if let Some(env) = mono_env {
                    child_translator.state.monomorphized = true;
                    child_translator.state.param_values = env
                        .values(self.ctx.db)
                        .iter()
                        .map(|(k, v)| (k.clone(), v.value.clone()))
                        .collect::<HashMap<String, Value>>();
                }
                child_module
                    .port_list()
                    .map(|ports| ports.ports().collect::<Vec<_>>())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|port| {
                        let name = port.name()?.text();
                        let width = port.width();
                        let direction = match port
                            .direction()
                            .and_then(|direction| direction.token())
                            .map(|token| token.text().to_owned())
                            .as_deref()
                        {
                            Some("input") => lucid_analysis::Direction::Input,
                            Some("output") => lucid_analysis::Direction::Output,
                            _ => lucid_analysis::Direction::InOut,
                        };
                        let instance_port = format!("{instance_name}.{name}");
                        let shape = child_translator.struct_array_info_for_ast(
                            &name,
                            width.clone(),
                            !instance_dimensions.is_empty(),
                        );
                        let flat_width = if let Some((type_width, width, dimensions)) = shape {
                            let mut all_dimensions = instance_dimensions.to_vec();
                            all_dimensions.extend(dimensions.iter().cloned());
                            let mut parent_width = type_width.clone();
                            for dimension in instance_dimensions.iter().rev() {
                                parent_width = match dimension.parse::<u32>() {
                                    Ok(size) => Width::Array(size, Box::new(parent_width)),
                                    Err(_) => Width::UnknownArray(Box::new(parent_width)),
                                };
                            }
                            self.state
                                .signal_widths
                                .insert(instance_port.clone(), parent_width);
                            self.state
                                .symbolic_dimensions
                                .insert(instance_port.clone(), all_dimensions);
                            let mut total_dimensions = instance_dimensions.to_vec();
                            total_dimensions.push(width.clone());
                            let total_width = product_expression(&total_dimensions);
                            self.state
                                .struct_array_widths
                                .insert(instance_port.clone(), total_width.clone());
                            self.state.flattened_signals.insert(instance_port.clone());
                            Some((width, total_width))
                        } else {
                            None
                        };
                        let (mut base, mut dims) =
                            child_translator.declaration_parts(width, port.is_signed());
                        let flat_width = flat_width.map(|(width, total_width)| {
                            base = "logic".to_owned();
                            dims = vec![packed_dimension(&total_width)];
                            width
                        });
                        if flat_width.is_none()
                            && let Some(struct_type) = self
                                .state
                                .instance_types
                                .get(&format!("{instance_name}.{name}"))
                        {
                            base = struct_type.clone();
                        }
                        Some(ChildPort {
                            name,
                            direction,
                            base,
                            dims,
                            unpacked_dims: Vec::new(),
                            flat_width,
                            sv_dims_default_only: false,
                        })
                    })
                    .collect()
            }
            ChildModule::Hls(interface) => interface
                .ports
                .iter()
                .map(|port| {
                    let key = format!("{instance_name}.{}", port.name);
                    let (base, dims) = if let Width::Struct(_) = &port.width
                        && let Some(struct_type) = self.state.instance_types.get(&key)
                    {
                        (struct_type.clone(), Vec::new())
                    } else if let Some(dims) = width_dimensions(&port.width) {
                        (
                            format!("logic{}", if port.signed { " signed" } else { "" }),
                            dims,
                        )
                    } else {
                        let bits =
                            super::types::type_bit_count(&port.width, &self.ctx.struct_layouts);
                        let dims = match bits {
                            Some(b) if b > 1 => vec![format!("[{}:0]", b - 1)],
                            _ => Vec::new(),
                        };
                        (
                            format!("logic{}", if port.signed { " signed" } else { "" }),
                            dims,
                        )
                    };
                    ChildPort {
                        name: port.name.clone(),
                        direction: port.direction,
                        base,
                        dims,
                        unpacked_dims: Vec::new(),
                        flat_width: None,
                        sv_dims_default_only: false,
                    }
                })
                .collect(),
            ChildModule::External(interface) => interface
                .ports
                .iter()
                .map(|port| {
                    let unpacked_count = port.sv_unpacked_dims.len();
                    let unpacked_dims: Vec<String> = port
                        .sv_unpacked_dims
                        .iter()
                        .map(|dim| replace_words(dim, rename))
                        .collect();
                    let fallback_packed_dims = || {
                        let mut inner_width = &port.width;
                        for _ in 0..unpacked_count {
                            match inner_width {
                                Width::Array(_, element) | Width::UnknownArray(element) => {
                                    inner_width = element;
                                }
                                _ => break,
                            }
                        }
                        width_dimensions(inner_width).unwrap_or_default()
                    };
                    let dims = match &port.sv_dims {
                        Some(dims) => {
                            let packed: Vec<String> = dims
                                .iter()
                                .skip(unpacked_count)
                                .map(|dimension| {
                                    packed_dimension(&replace_words(dimension, rename))
                                })
                                .collect();
                            if packed.is_empty() && unpacked_count > 0 {
                                fallback_packed_dims()
                            } else {
                                packed
                            }
                        }
                        None => fallback_packed_dims(),
                    };
                    let base_kw = if port.direction == lucid_analysis::Direction::InOut {
                        "wire"
                    } else {
                        "logic"
                    };
                    ChildPort {
                        name: port.name.clone(),
                        direction: port.direction,
                        base: format!("{base_kw}{}", if port.signed { " signed" } else { "" }),
                        dims,
                        unpacked_dims,
                        flat_width: None,
                        sv_dims_default_only: port.sv_dims_default_only,
                    }
                })
                .collect(),
        }
    }

    pub(super) fn assign_block(
        &mut self,
        sections: &mut ModuleSections,
        block: &ast::AssignBlock,
        inherited_params: &Connections,
        inherited_ports: &Connections,
    ) {
        let (params, ports) = self.collect_connections(
            block
                .con_list()
                .map(|connections| connections.connections().collect())
                .unwrap_or_default(),
            inherited_params,
            inherited_ports,
        );
        // Connection-block values are broadcast to every instance of an array.
        let params = params
            .into_iter()
            .map(|(name, connection)| {
                (
                    name,
                    Connection {
                        local: false,
                        ..connection
                    },
                )
            })
            .collect::<Connections>();
        let ports = ports
            .into_iter()
            .map(|(name, connection)| {
                (
                    name,
                    Connection {
                        local: false,
                        ..connection
                    },
                )
            })
            .collect::<Connections>();
        for child in block.syntax().children() {
            if let Some(instance) = ast::ModuleInst::cast(child.clone()) {
                self.instance(sections, &instance, &params, &ports);
            } else if let Some(dff) = ast::DffDec::cast(child.clone()) {
                self.dff(sections, &dff, &params, &ports);
            } else if let Some(nested) = ast::AssignBlock::cast(child) {
                self.assign_block(sections, &nested, &params, &ports);
            }
        }
    }

    pub(super) fn collect_connections(
        &mut self,
        connections: Vec<ast::Connection>,
        inherited_params: &Connections,
        inherited_ports: &Connections,
    ) -> (Connections, Connections) {
        let mut params = inherited_params.clone();
        let mut ports = inherited_ports.clone();
        for connection in connections {
            match connection {
                ast::Connection::Sig(connection) => {
                    let Some(name) = connection.name().map(|name| name.text()) else {
                        continue;
                    };
                    ports.insert(
                        name,
                        Connection {
                            expr: connection.value(),
                            local: true,
                        },
                    );
                }
                ast::Connection::Param(connection) => {
                    let Some(name) = connection.name().map(|name| name.text()) else {
                        continue;
                    };
                    params.insert(
                        name,
                        Connection {
                            expr: connection.value(),
                            local: true,
                        },
                    );
                }
            }
        }
        (params, ports)
    }

    pub(super) fn connection_value(
        &mut self,
        connection: &Connection,
        name: &str,
        parameter: bool,
        mode: SignalMode,
    ) -> String {
        match &connection.expr {
            Some(ast::Expr::Signal(signal)) if mode != SignalMode::Read => {
                self.signal_with(signal, mode)
            }
            Some(expression) => self.expression(expression),
            None if parameter => self.param_sv(name),
            None => self.named_signal(&[name.to_owned()], mode),
        }
    }
}

fn push_named_connections(text: &mut String, indent: &str, connections: &[(String, String)]) {
    for (index, (name, value)) in connections.iter().enumerate() {
        text.push_str(&format!(
            "{indent}    .{name}({value}){}\n",
            comma_suffix(index, connections.len())
        ));
    }
}

fn child_net_slice(
    net: &str,
    port: &ChildPort,
    index_names: &[String],
    counts: &[String],
    index_suffix: &str,
) -> String {
    let Some(width) = &port.flat_width else {
        return format!("{net}{index_suffix}");
    };
    if counts.is_empty() {
        return net.to_owned();
    }
    let mut terms = Vec::new();
    for (index, variable) in index_names.iter().enumerate() {
        let mut stride = counts[index + 1..].to_vec();
        stride.push(width.clone());
        terms.push(format!("({variable}) * ({})", product_expression(&stride)));
    }
    let offset = terms.join(" + ");
    if width == "1" {
        format!("{net}[{offset}]")
    } else {
        format!("{net}[{offset} +: ({width})]")
    }
}

fn linear_to_coords(mut linear: usize, dims: &[usize]) -> Vec<usize> {
    let mut coords = vec![0; dims.len()];
    for (idx, &dim) in dims.iter().enumerate().rev() {
        if dim > 0 {
            coords[idx] = linear % dim;
            linear /= dim;
        }
    }
    coords
}

fn expr_references_any_ident(expr: &ast::Expr, names: &HashSet<String>) -> bool {
    expr.syntax().descendants_with_tokens().any(|elem| {
        elem.as_token().is_some_and(|token| {
            matches!(
                token.kind(),
                lucid_syntax::SyntaxKind::CONST_ID
                    | lucid_syntax::SyntaxKind::TYPE_ID
                    | lucid_syntax::SyntaxKind::SPACE_ID
            ) && names.contains(token.text())
        })
    })
}

struct UnpackedDimSpec {
    count_expr: String,
    low_expr: Option<String>,
}

fn split_top_level_colon(expr: &str) -> Option<(&str, &str)> {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut ternary = 0usize;
    for (idx, ch) in expr.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '[' => bracket += 1,
            ']' => bracket = bracket.saturating_sub(1),
            '?' if paren == 0 && bracket == 0 => ternary += 1,
            ':' if paren == 0 && bracket == 0 => {
                if ternary > 0 {
                    ternary -= 1;
                } else {
                    return Some((&expr[..idx], &expr[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_unpacked_dim_spec(raw: &str) -> UnpackedDimSpec {
    let inner = raw
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(raw)
        .trim();
    if let Some((left, right)) = split_top_level_colon(inner) {
        let left = left.trim();
        let right = right.trim();
        if let (Ok(l), Ok(r)) = (left.parse::<i64>(), right.parse::<i64>()) {
            let count = l.abs_diff(r) + 1;
            let low = l.min(r);
            return UnpackedDimSpec {
                count_expr: count.to_string(),
                low_expr: (low != 0).then(|| low.to_string()),
            };
        }
        if left == "0" {
            return UnpackedDimSpec {
                count_expr: format!("(({right}) + 1)"),
                low_expr: None,
            };
        }
        if right == "0" {
            return UnpackedDimSpec {
                count_expr: format!("(({left}) + 1)"),
                low_expr: None,
            };
        }
        return UnpackedDimSpec {
            count_expr: format!(
                "((({left}) >= ({right})) ? (({left}) - ({right}) + 1) : (({right}) - ({left}) + 1))"
            ),
            low_expr: Some(format!("((({left}) >= ({right})) ? ({right}) : ({left}))")),
        };
    }
    UnpackedDimSpec {
        count_expr: inner.to_owned(),
        low_expr: None,
    }
}

fn emit_unpacked_port_bridge(
    sections: &mut ModuleSections,
    packed_net: &str,
    unpacked_net: &str,
    direction: lucid_analysis::Direction,
    arr_counts: &[String],
    unpacked_specs: &[UnpackedDimSpec],
) {
    if direction == lucid_analysis::Direction::InOut || unpacked_specs.is_empty() {
        return;
    }
    let total_loops = arr_counts.len() + unpacked_specs.len();
    let mut genvars = Vec::with_capacity(total_loops);
    for idx in 0..total_loops {
        let gv = crate::names::legal_name(format!("G_{packed_net}_{idx}"));
        sections.assigns.push_str(&format!("    genvar {gv};\n"));
        genvars.push(gv);
    }
    sections.assigns.push_str("    generate\n");
    let mut packed_idx = String::new();
    let mut unpacked_idx = String::new();
    for (idx, count) in arr_counts.iter().enumerate() {
        let gv = &genvars[idx];
        let indent = "    ".repeat(idx + 2);
        let blk = crate::names::legal_name(format!("g_{packed_net}_{idx}"));
        sections.assigns.push_str(&format!(
            "{indent}for ({gv} = 0; {gv} < ({count}); {gv} = {gv} + 1) begin : {blk}\n"
        ));
        packed_idx.push_str(&format!("[{gv}]"));
        unpacked_idx.push_str(&format!("[{gv}]"));
    }
    for (u_idx, spec) in unpacked_specs.iter().enumerate() {
        let loop_idx = arr_counts.len() + u_idx;
        let gv = &genvars[loop_idx];
        let indent = "    ".repeat(loop_idx + 2);
        let blk = crate::names::legal_name(format!("g_{packed_net}_{loop_idx}"));
        sections.assigns.push_str(&format!(
            "{indent}for ({gv} = 0; {gv} < ({}); {gv} = {gv} + 1) begin : {blk}\n",
            spec.count_expr
        ));
        packed_idx.push_str(&format!("[{gv}]"));
        if let Some(low) = &spec.low_expr {
            unpacked_idx.push_str(&format!("[({low}) + {gv}]"));
        } else {
            unpacked_idx.push_str(&format!("[{gv}]"));
        }
    }
    let body_indent = "    ".repeat(total_loops + 2);
    match direction {
        lucid_analysis::Direction::Input => {
            sections.assigns.push_str(&format!(
                "{body_indent}assign {unpacked_net}{unpacked_idx} = {packed_net}{packed_idx};\n"
            ));
        }
        lucid_analysis::Direction::Output => {
            sections.assigns.push_str(&format!(
                "{body_indent}assign {packed_net}{packed_idx} = {unpacked_net}{unpacked_idx};\n"
            ));
        }
        lucid_analysis::Direction::InOut => {}
    }
    for idx in (0..total_loops).rev() {
        let indent = "    ".repeat(idx + 2);
        sections.assigns.push_str(&format!("{indent}end\n"));
    }
    sections.assigns.push_str("    endgenerate\n");
}
