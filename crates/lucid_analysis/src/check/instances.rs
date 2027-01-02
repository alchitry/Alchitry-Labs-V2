use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{Label, Severity};
use lucid_syntax::{SyntaxKind, ast, parse};
use text_size::TextRange;

use crate::codes;
use crate::db::{Direction, ModuleRef, ParamEnv};
use crate::eval::EvalScope;
use crate::scope::Scope;
use crate::signature::{module_interface_with_sim, module_signature_with_sim};
use crate::value::{Constness, ExprInfo, Value, Width};

use super::{CheckContext, DUPLICATE_BODY_NAME, INVALID_DIMENSIONS, SignalKind};

const UNKNOWN_MODULE: &str = "L0401";
const MISSING_PARAMETER: &str = codes::MISSING_PARAMETER;
const UNKNOWN_PARAMETER: &str = "L0403";
const DUPLICATE_CONNECTION: &str = "L0404";
const UNKNOWN_PORT: &str = "L0405";
const MISSING_PORT: &str = codes::MISSING_PORT;
const DIRECT_OUTPUT: &str = "L0407";
const INOUT_MISMATCH: &str = "L0408";
const INSTANCE_ARRAY_INOUT: &str = "L0409";
const PARAMETER_CONSTRAINT: &str = "L0410";

#[derive(Clone)]
struct ConnectionEntry {
    name: String,
    value: Option<ast::Expr>,
    has_parens: bool,
    is_param: bool,
    range: text_size::TextRange,
    inherited: bool,
}

#[derive(Clone)]
struct ParameterEntry {
    name: String,
    default: Option<ExprInfo>,
    has_default: bool,
    default_expr: Option<String>,
    test_only: bool,
    constraint: Option<String>,
}

impl CheckContext<'_> {
    pub(crate) fn check_module_instance(
        &mut self,
        instance: ast::ModuleInst,
        inherited: &[ast::Connection],
    ) {
        let Some(module_name) = instance.module_name() else {
            return;
        };
        let Some(instance_name) = instance.name() else {
            return;
        };
        let module_name = module_name.text();
        let instance_text = instance_name.text();
        let instance_range = instance_name.syntax().text_range();
        if !crate::names::is_lowercase_name(&instance_text) {
            self.emit(
                instance_range,
                Severity::Error,
                super::DECLARATION_NAME_CASE,
                format!(
                    "Instance name '{instance_text}' must start with a lowercase letter (snake_case)."
                ),
                Vec::new(),
            );
        }
        if let Some(previous) = self.declarations.insert(
            instance_text.clone(),
            super::Declaration {
                range: instance_range,
            },
        ) {
            self.emit(
                instance_range,
                Severity::Error,
                DUPLICATE_BODY_NAME,
                format!(
                    "Duplicate declaration '{instance_text}'. Rename or remove one of the declarations."
                ),
                vec![Label {
                    file: self.file.id(self.db),
                    range: previous.range,
                    message: "previously declared here".to_owned(),
                }],
            );
        }

        let allowed_unconnected = self.parse_instance_allow_unconnected(&instance);

        let project_index = crate::index::project_index(self.db, self.project);
        let Some(module_ref) = project_index.module(&module_name) else {
            self.emit(
                module_name_range(&instance),
                Severity::Error,
                UNKNOWN_MODULE,
                format!(
                    "Unknown module '{module_name}'. Check the spelling or add the file/component defining '{module_name}' to the project."
                ),
                Vec::new(),
            );
            return;
        };
        let local_connections: Vec<_> = instance
            .inst_cons()
            .map(|inst_cons| inst_cons.connections().collect())
            .unwrap_or_default();
        let (param_connections, port_connections) =
            self.connection_maps(inherited, &local_connections);
        let array_sizes = self.resolve_instance_array(&instance);

        let (parameters, external_interface) = match module_ref {
            ModuleRef::Lucid(module) => {
                let signature =
                    module_signature_with_sim(self.db, self.project, module, self.scope.is_sim());
                (
                    signature
                        .params
                        .iter()
                        .map(|param| ParameterEntry {
                            name: param.name.clone(),
                            has_default: param.default.is_some(),
                            default: param.default.clone(),
                            default_expr: param.default_expr.clone(),
                            test_only: param.test_only,
                            constraint: param.constraint.clone(),
                        })
                        .collect::<Vec<_>>(),
                    None,
                )
            }
            ModuleRef::External(external) => {
                let interface = external.interface(self.db).clone();
                (
                    interface
                        .params
                        .iter()
                        .map(|param| ParameterEntry {
                            name: param.name.clone(),
                            has_default: param.has_default || param.default.is_some(),
                            default: param
                                .default
                                .clone()
                                .map(|value| ExprInfo::new(value, Constness::Constant)),
                            default_expr: None,
                            test_only: false,
                            constraint: None,
                        })
                        .collect(),
                    Some(interface),
                )
            }
        };

        for connection in param_connections.values() {
            if !parameters.iter().any(|param| param.name == connection.name) {
                let available = if parameters.is_empty() {
                    format!("Module '{module_name}' has no parameters.")
                } else {
                    let names: Vec<_> = parameters.iter().map(|p| format!("#{}", p.name)).collect();
                    format!("Available parameters: {}.", names.join(", "))
                };
                self.emit(
                    connection.range,
                    Severity::Error,
                    UNKNOWN_PARAMETER,
                    format!(
                        "Unknown parameter '{}' on module '{module_name}'. {available}",
                        connection.name
                    ),
                    Vec::new(),
                );
            }
        }

        let mut values = Vec::new();
        let mut explicit_parameters = HashMap::new();
        for parameter in &parameters {
            let connected = param_connections.get(&parameter.name);
            let value = if let Some(connection) = connected {
                explicit_parameters.insert(parameter.name.clone(), connection.range);
                self.record_connection_reads(connection);
                self.connection_value(connection, None)
            } else if let Some(default) = &parameter.default {
                if parameter.test_only {
                    self.emit(
                        instance_range,
                        Severity::Error,
                        MISSING_PARAMETER,
                        format!(
                            "Missing required parameter '{}' on module '{module_name}'. Pass '#{}(...)' on the instance.",
                            parameter.name, parameter.name
                        ),
                        Vec::new(),
                    );
                }
                default.clone()
            } else if parameter.has_default {
                ExprInfo::undefined(Width::Unknown, Constness::Fixed)
            } else {
                self.emit(
                    instance_range,
                    Severity::Error,
                    MISSING_PARAMETER,
                    format!(
                        "Missing required parameter '{}' on module '{module_name}'. Pass '#{}(...)' on the instance.",
                        parameter.name, parameter.name
                    ),
                    Vec::new(),
                );
                ExprInfo::undefined(Width::Unknown, Constness::Fixed)
            };
            let compatibility_sizes = connected
                .filter(|connection| connection.inherited)
                .map_or(array_sizes.as_slice(), |_| &[]);
            let incompatible = if value.is_poisoned() {
                false
            } else if let Some(default) = &parameter.default {
                !parameter_width_compatible(compatibility_sizes, &default.width(), &value.width())
            } else if connected.is_some() {
                let actual_width = value.width();
                let width = if compatibility_sizes.is_empty() {
                    Some(&actual_width)
                } else {
                    strip_instance_dimensions(&actual_width, compatibility_sizes)
                };
                width.is_none_or(|width| !width.is_simple())
            } else {
                false
            };
            if incompatible {
                self.emit(
                    connected.map_or(instance_range, |connection| connection.range),
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!(
                        "Parameter '{}' on module '{module_name}' has an incompatible width ({}). Match the expected parameter dimensions.",
                        parameter.name,
                        value.width()
                    ),
                    Vec::new(),
                );
            }
            values.push((parameter.name.clone(), value));
        }

        let instance_params = instance_parameter_envs(
            &values,
            &parameters,
            &param_connections,
            &array_sizes,
            self.scope.globals(),
        );

        for parameter in &parameters {
            let Some(constraint) = &parameter.constraint else {
                continue;
            };
            let range = explicit_parameters
                .get(&parameter.name)
                .copied()
                .unwrap_or(instance_range);
            let Some(expression) = parse_expression(constraint) else {
                continue;
            };
            for env_values in &instance_params {
                let mut constraint_scope = Scope::new(self.scope.globals().clone());
                for (name, value) in env_values {
                    constraint_scope.add_param(name.clone(), value.clone());
                }
                let mut eval_diagnostics = Vec::new();
                let result =
                    crate::eval::evaluate(&expression, &constraint_scope, &mut eval_diagnostics);
                for diagnostic in eval_diagnostics {
                    self.emit_eval_diagnostic(diagnostic);
                }
                if !result.is_poisoned()
                    && result.constness.is_known()
                    && result.value.logical_truth() == crate::value::Bit::B0
                {
                    self.emit(
                        range,
                        Severity::Error,
                        PARAMETER_CONSTRAINT,
                        format!(
                            "Parameter '{}' does not satisfy its constraint '{constraint}'. Pass a value that satisfies '{constraint}'.",
                            parameter.name
                        ),
                        Vec::new(),
                    );
                    break;
                }
            }
        }
        let mut interfaces = if let Some(interface) = external_interface {
            vec![interface]
        } else {
            instance_params
                .iter()
                .map(|values| {
                    module_interface_with_sim(
                        self.db,
                        self.project,
                        module_ref,
                        ParamEnv::new(self.db, values.clone()),
                        self.scope.is_sim(),
                    )
                    .clone()
                })
                .collect()
        };
        let interface = interfaces.remove(0);
        for other in &interfaces {
            for port in &interface.ports {
                if other
                    .ports
                    .iter()
                    .find(|other_port| other_port.name == port.name)
                    .is_some_and(|other_port| other_port.width != port.width)
                {
                    self.emit(
                        instance_range,
                        Severity::Error,
                        INVALID_DIMENSIONS,
                        format!(
                            "Instance array parameter values produce incompatible widths for port '{}' across elements. Ensure every instance array element produces the same port width.",
                            port.name
                        ),
                        Vec::new(),
                    );
                    break;
                }
            }
        }

        for connection in port_connections.values() {
            if !interface
                .ports
                .iter()
                .any(|port| port.name == connection.name)
            {
                let available = if interface.ports.is_empty() {
                    format!("Module '{module_name}' has no ports.")
                } else {
                    let names: Vec<_> = interface
                        .ports
                        .iter()
                        .map(|p| format!(".{}", p.name))
                        .collect();
                    format!("Available ports: {}.", names.join(", "))
                };
                self.emit(
                    connection.range,
                    Severity::Error,
                    UNKNOWN_PORT,
                    format!(
                        "Unknown port '{}' on module '{module_name}'. {available}",
                        connection.name
                    ),
                    Vec::new(),
                );
            }
        }

        let mut allowed_output_ports = HashSet::new();
        for (port_name, port_range) in &allowed_unconnected.ports {
            match interface.ports.iter().find(|port| port.name == *port_name) {
                None => {
                    self.emit(
                        *port_range,
                        Severity::Warning,
                        codes::INVALID_ATTRIBUTE,
                        format!(
                            "Unknown port '{port_name}' on module '{module_name}' in '#[allow(unconnected(...))]'. Remove it or specify one of the module's output ports."
                        ),
                        Vec::new(),
                    );
                }
                Some(port) if port.direction != Direction::Output => {
                    self.emit(
                        *port_range,
                        Severity::Warning,
                        codes::INVALID_ATTRIBUTE,
                        format!(
                            "Port '{port_name}' on module '{module_name}' is not an output port. '#[allow(unconnected(...))]' only applies to output ports."
                        ),
                        Vec::new(),
                    );
                }
                Some(_) => {
                    allowed_output_ports.insert(port_name.as_str());
                }
            }
        }

        for port in &interface.ports {
            let width = instance_port_width(&array_sizes, &port.width);
            let port_key = format!("{instance_text}.{}", port.name);
            let connected = port_connections.contains_key(&port.name)
                || self.wired_instance_ports.contains(&port_key);
            let allow_unconnected = port.direction == Direction::Output
                && (allowed_unconnected.all || allowed_output_ports.contains(port.name.as_str()));
            self.record_signal_with_allow(
                port_key.clone(),
                match port.direction {
                    Direction::Input => SignalKind::InstanceInput,
                    Direction::Output => SignalKind::InstanceOutput,
                    Direction::InOut => SignalKind::InstanceInOut,
                },
                port_connections
                    .get(&port.name)
                    .map_or(instance_range, |connection| connection.range),
                connected,
                allow_unconnected,
            );
            self.widths.insert(port_key.clone(), width.clone());
            self.signedness.insert(port_key.clone(), port.signed);
            if port.direction == Direction::Output {
                self.readonly.insert(port_key);
            }
            self.scope.add_local(
                vec![instance_text.clone(), port.name.clone()],
                super::undefined_info(width, port.signed, Constness::Dynamic),
            );
        }
        let previous_driver_source = self.begin_driver_source();
        for port in &interface.ports {
            let Some(connection) = port_connections.get(&port.name) else {
                if self
                    .wired_instance_ports
                    .contains(&format!("{instance_text}.{}", port.name))
                {
                    continue;
                }
                let optional_clock_reset = module_name == "clk_wiz_0" && port.name == "resetn";
                if !optional_clock_reset
                    && matches!(
                        port.direction,
                        crate::db::Direction::Input | crate::db::Direction::InOut
                    )
                {
                    self.emit(
                        instance_range,
                        Severity::Error,
                        MISSING_PORT,
                        format!(
                            "Missing required port '{}' on module '{module_name}'. Connect '.{}(...)' on the instance, in a connection block, or assign '{instance_text}.{}' in an always block.",
                            port.name, port.name, port.name
                        ),
                        Vec::new(),
                    );
                }
                continue;
            };
            if port.direction == Direction::InOut && !array_sizes.is_empty() && connection.inherited
            {
                self.emit(
                    connection.range,
                    Severity::Error,
                    INSTANCE_ARRAY_INOUT,
                    format!(
                        "Inout port '.{}' cannot be connected through a connection block on an instance array. Connect it directly on the instance instead.",
                        port.name
                    ),
                    Vec::new(),
                );
            }
            let actual = self.connection_value(connection, Some(port.direction));
            if actual.is_poisoned() {
                continue;
            }
            if port.direction == Direction::Output
                && connection
                    .value
                    .as_ref()
                    .is_some_and(|value| !matches!(value, ast::Expr::Signal(_)))
            {
                self.emit(
                    connection.range,
                    Severity::Error,
                    DIRECT_OUTPUT,
                    format!(
                        "Output port '.{}' must connect directly to a writable signal name, not an expression.",
                        port.name
                    ),
                    Vec::new(),
                );
                continue;
            }
            let (full_signal_name, signal_name) = match &connection.value {
                Some(ast::Expr::Signal(signal)) => {
                    let names: Vec<_> = signal.names().map(|name| name.text()).collect();
                    let full = names.join(".");
                    let resolved = (1..=names.len())
                        .rev()
                        .map(|length| names[..length].join("."))
                        .find(|name| self.widths.contains_key(name))
                        .or_else(|| names.first().cloned())
                        .unwrap_or_else(|| connection.name.clone());
                    (full, resolved)
                }
                _ => (connection.name.clone(), connection.name.clone()),
            };
            if port.direction == Direction::InOut
                && self.directions.get(&signal_name) != Some(&Direction::InOut)
            {
                self.emit(
                    connection.range,
                    Severity::Error,
                    INOUT_MISMATCH,
                    format!(
                        "Inout port '.{}' must connect directly to an 'inout' port of this module.",
                        port.name
                    ),
                    Vec::new(),
                );
            }
            if port.direction == Direction::Output {
                if self.readonly.contains(&full_signal_name) || self.readonly.contains(&signal_name)
                {
                    self.emit(
                        connection.range,
                        Severity::Error,
                        super::WRITE_READ_ONLY,
                        format!(
                            "Cannot connect output port '.{}' to read-only signal '{full_signal_name}'. Connect it to an output port, sig, or dff '.d' instead.",
                            port.name
                        ),
                        Vec::new(),
                    );
                }
                if let Some(ast::Expr::Signal(signal)) = &connection.value {
                    for expression in crate::eval::select::signal_selection_exprs(signal) {
                        self.record_reads(&expression);
                    }
                }
                self.record_write(&signal_name, connection.range);
            } else {
                self.record_connection_reads(connection);
                if port.direction == Direction::InOut {
                    self.record_write(&signal_name, connection.range);
                    let port_name = format!("{instance_text}.{}", port.name);
                    self.facts.reads.push(super::SignalAccess {
                        name: port_name.clone(),
                        start: u32::from(connection.range.start()),
                        end: u32::from(connection.range.end()),
                        source: self.current_source,
                    });
                    self.record_write(&port_name, connection.range);
                }
            }
            if array_sizes.is_empty() || connection.inherited {
                if port.direction == Direction::Output {
                    let port_source =
                        super::undefined_info(port.width.clone(), port.signed, Constness::Dynamic);
                    self.check_width_assignment(
                        &actual.width(),
                        &port_source,
                        None,
                        connection.range,
                        "Port connection",
                    );
                } else {
                    self.check_width_assignment(
                        &port.width,
                        &actual,
                        connection.value.as_ref(),
                        connection.range,
                        "Port connection",
                    );
                }
            } else if !instance_array_port_compatible(&array_sizes, &port.width, &actual.width()) {
                self.emit(
                    connection.range,
                    Severity::Error,
                    INVALID_DIMENSIONS,
                    format!(
                        "Port '{}' on instance array '{instance_text}' has an incompatible width ({}). Match the instance array dimensions and port width ({}).",
                        port.name,
                        actual.width(),
                        port.width
                    ),
                    Vec::new(),
                );
            }
        }
        self.end_driver_source(previous_driver_source);

        self.facts.instances.push(super::InstanceFact {
            module_name,
            instance_name: instance_text,
            params: instance_params.first().cloned().unwrap_or(values),
            instance_params,
            array_sizes,
            start: u32::from(instance_range.start()),
            end: u32::from(instance_range.end()),
        });
    }

    pub(crate) fn check_assign_block(
        &mut self,
        block: ast::AssignBlock,
        inherited: &[ast::Connection],
    ) {
        let mut connections = inherited.to_vec();
        if let Some(list) = block.con_list() {
            connections.extend(list.connections());
        }
        for child in block.syntax().children() {
            match child.kind() {
                SyntaxKind::MODULE_INST => {
                    if let Some(instance) = ast::ModuleInst::cast(child) {
                        self.check_module_instance(instance, &connections);
                    }
                }
                SyntaxKind::DFF_DEC => {
                    if let Some(dff) = ast::DffDec::cast(child) {
                        self.check_dff(dff.clone());
                        self.check_dff_instance(dff, &connections);
                    }
                }
                SyntaxKind::ASSIGN_BLOCK => {
                    if let Some(nested) = ast::AssignBlock::cast(child) {
                        self.check_assign_block(nested, &connections);
                    }
                }
                _ => {}
            }
        }
    }

    fn connection_maps(
        &self,
        inherited: &[ast::Connection],
        local: &[ast::Connection],
    ) -> (
        HashMap<String, ConnectionEntry>,
        HashMap<String, ConnectionEntry>,
    ) {
        let mut params = HashMap::new();
        let mut ports = HashMap::new();
        for (connection, is_inherited) in inherited
            .iter()
            .map(|connection| (connection, true))
            .chain(local.iter().map(|connection| (connection, false)))
        {
            let (entry, is_param) = match connection {
                ast::Connection::Param(connection) => (
                    ConnectionEntry {
                        name: connection
                            .name()
                            .map(|name| name.text())
                            .unwrap_or_default(),
                        value: connection.value(),
                        has_parens: connection.has_parens(),
                        is_param: true,
                        range: connection.syntax().text_range(),
                        inherited: is_inherited,
                    },
                    true,
                ),
                ast::Connection::Sig(connection) => (
                    ConnectionEntry {
                        name: connection
                            .name()
                            .map(|name| name.text())
                            .unwrap_or_default(),
                        value: connection.value(),
                        has_parens: connection.has_parens(),
                        is_param: false,
                        range: connection.syntax().text_range(),
                        inherited: is_inherited,
                    },
                    false,
                ),
            };
            let map = if is_param { &mut params } else { &mut ports };
            if let Some(previous) = map.insert(entry.name.clone(), entry.clone()) {
                self.emit(
                    entry.range,
                    Severity::Error,
                    DUPLICATE_CONNECTION,
                    format!(
                        "Connection '{}' is assigned more than once. Remove the duplicate connection.",
                        entry.name
                    ),
                    vec![Label {
                        file: self.file.id(self.db),
                        range: previous.range,
                        message: "previously assigned here".to_owned(),
                    }],
                );
            }
        }
        (params, ports)
    }

    fn connection_value(
        &mut self,
        connection: &ConnectionEntry,
        direction: Option<Direction>,
    ) -> ExprInfo {
        if let Some(expression) = &connection.value {
            if direction == Some(Direction::Output)
                && let ast::Expr::Signal(signal) = expression
                && let Some(dff_name) = self.missing_dff_suffix(signal)
            {
                self.emit(
                    signal.syntax().text_range(),
                    Severity::Error,
                    codes::MISSING_DFF_SUFFIX,
                    format!(
                        "DFF '{dff_name}' requires a '.d' or '.q' suffix. Use '{dff_name}.d' to write to the DFF."
                    ),
                    Vec::new(),
                );
                for sel_expr in crate::eval::select::signal_selection_exprs(signal) {
                    let _ = self.evaluate(&sel_expr);
                    self.record_reads(&sel_expr);
                }
                return ExprInfo::poison();
            }
            if direction == Some(Direction::InOut)
                && let ast::Expr::Signal(signal) = expression
                && self.missing_dff_suffix(signal).is_some()
            {
                self.emit(
                    connection.range,
                    Severity::Error,
                    INOUT_MISMATCH,
                    format!(
                        "Inout port '.{}' must connect directly to an 'inout' port of this module.",
                        connection.name
                    ),
                    Vec::new(),
                );
                return ExprInfo::poison();
            }
            return self.evaluate(expression);
        }
        if connection.has_parens {
            let (prefix, kind) = if connection.is_param {
                ("#", "parameter")
            } else {
                (".", "port")
            };
            self.emit(
                connection.range,
                Severity::Error,
                codes::MISSING_CONNECTION_VALUE,
                format!(
                    "Missing value for {kind} '{prefix}{}()'. Provide an expression inside '()' or omit '()' to connect to a signal named '{}'.",
                    connection.name, connection.name
                ),
                Vec::new(),
            );
            return ExprInfo::poison();
        }
        if let Some(value) = self
            .scope
            .resolve_signal(std::slice::from_ref(&connection.name))
        {
            return value;
        }
        if !connection.is_param && self.scope.is_dff(&connection.name) {
            if direction == Some(Direction::InOut) {
                self.emit(
                    connection.range,
                    Severity::Error,
                    INOUT_MISMATCH,
                    format!(
                        "Inout port '.{}' must connect directly to an 'inout' port of this module.",
                        connection.name
                    ),
                    Vec::new(),
                );
                return ExprInfo::poison();
            }
            let (suffix, action) = if direction == Some(Direction::Output) {
                ("d", "write to the DFF")
            } else {
                ("q", "read the DFF's value")
            };
            self.emit(
                connection.range,
                Severity::Error,
                codes::MISSING_DFF_SUFFIX,
                format!(
                    "DFF '{}' requires a '.d' or '.q' suffix. Connect '.{}({}.{suffix})' to {action}.",
                    connection.name, connection.name, connection.name
                ),
                Vec::new(),
            );
            return ExprInfo::poison();
        }
        self.emit(
            connection.range,
            Severity::Error,
            codes::UNKNOWN_SIGNAL,
            format!(
                "Shorthand connection '{}' could not find a signal named '{}' in scope. Pass an explicit value like '.{}(my_sig)' or declare '{}'.",
                connection.name, connection.name, connection.name, connection.name
            ),
            Vec::new(),
        );
        ExprInfo::poison()
    }

    fn record_connection_reads(&mut self, connection: &ConnectionEntry) {
        if let Some(expression) = &connection.value {
            self.record_reads(expression);
        } else if !connection.has_parens && self.widths.contains_key(&connection.name) {
            self.facts.reads.push(super::SignalAccess {
                name: connection.name.clone(),
                start: u32::from(connection.range.start()),
                end: u32::from(connection.range.end()),
                source: self.current_source,
            });
            self.mark_instance_port_connected(&connection.name);
        }
    }

    fn parse_instance_allow_unconnected(&self, instance: &ast::ModuleInst) -> AllowUnconnected {
        let mut parsed = AllowUnconnected::default();
        for attr in instance.attributes() {
            let Some(name_node) = attr.name() else {
                continue;
            };
            let name = name_node.text();
            let range = attr.syntax().text_range();
            // Timing/CDC attributes are validated by `CheckContext::check_attributes`.
            if matches!(name.as_str(), "async_reg" | "cdc_max_delay" | "false_path") {
                continue;
            }
            if name != "allow" {
                self.emit(
                    range,
                    Severity::Error,
                    codes::INVALID_ATTRIBUTE,
                    format!(
                        "Unknown instance attribute '#[{name}]'. Supported attributes are '#[allow(unconnected)]', '#[allow(unconnected(port1, ...))]', and '#[async_reg]'."
                    ),
                    Vec::new(),
                );
                continue;
            }
            let args: Vec<_> = attr.args().collect();
            if args.is_empty() {
                self.emit(
                    range,
                    Severity::Error,
                    codes::INVALID_ATTRIBUTE,
                    "Attribute '#[allow(...)]' requires at least one lint argument (e.g. '#[allow(unconnected)]')",
                    Vec::new(),
                );
                continue;
            }
            for arg in args {
                let arg_range = arg.syntax().text_range();
                if arg.name().is_some() {
                    self.emit(
                        arg_range,
                        Severity::Error,
                        codes::INVALID_ATTRIBUTE,
                        "Attribute '#[allow(...)]' does not accept named arguments. Write '#[allow(unconnected)]' or '#[allow(unconnected(port1, ...))]'.",
                        Vec::new(),
                    );
                    continue;
                }
                match arg.value() {
                    Some(ast::Expr::Signal(signal))
                        if signal.bit_selection().is_none() && signal.names().count() == 1 =>
                    {
                        let lint = signal.name().map(|name| name.text()).unwrap_or_default();
                        if lint == "unconnected" {
                            parsed.all = true;
                        } else {
                            self.emit(
                                arg_range,
                                Severity::Error,
                                codes::INVALID_ATTRIBUTE,
                                format!(
                                    "Unknown lint '{lint}' in '#[allow(...)]'. Expected 'unconnected' or 'unconnected(port1, ...)'."
                                ),
                                Vec::new(),
                            );
                        }
                    }
                    Some(ast::Expr::Call(call)) => {
                        let lint = call.name().map(|name| name.text()).unwrap_or_default();
                        if lint != "unconnected" {
                            self.emit(
                                arg_range,
                                Severity::Error,
                                codes::INVALID_ATTRIBUTE,
                                format!(
                                    "Unknown lint '{lint}' in '#[allow(...)]'. Expected 'unconnected' or 'unconnected(port1, ...)'."
                                ),
                                Vec::new(),
                            );
                            continue;
                        }
                        let port_args: Vec<_> = call.args().collect();
                        if port_args.is_empty() {
                            self.emit(
                                call.syntax().text_range(),
                                Severity::Error,
                                codes::INVALID_ATTRIBUTE,
                                "'unconnected(...)' requires at least one output port name, or use bare '#[allow(unconnected)]' to allow all unconnected outputs.",
                                Vec::new(),
                            );
                            continue;
                        }
                        for port_arg in port_args {
                            match &port_arg {
                                ast::Expr::Signal(signal)
                                    if signal.bit_selection().is_none()
                                        && signal.names().count() == 1 =>
                                {
                                    if let Some(port_name) = signal.name() {
                                        parsed.ports.push((
                                            port_name.text(),
                                            port_name.syntax().text_range(),
                                        ));
                                    }
                                }
                                _ => {
                                    self.emit(
                                        port_arg.syntax().text_range(),
                                        Severity::Error,
                                        codes::INVALID_ATTRIBUTE,
                                        "Expected an output port name in '#[allow(unconnected(...))]' (e.g. '#[allow(unconnected(out_a, out_b))]').",
                                        Vec::new(),
                                    );
                                }
                            }
                        }
                    }
                    _ => {
                        self.emit(
                            arg_range,
                            Severity::Error,
                            codes::INVALID_ATTRIBUTE,
                            "Expected 'unconnected' or 'unconnected(port1, ...)' in '#[allow(...)]'",
                            Vec::new(),
                        );
                    }
                }
            }
        }
        parsed
    }

    fn resolve_instance_array(&mut self, instance: &ast::ModuleInst) -> Vec<u32> {
        instance
            .array_sizes()
            .filter_map(|size| self.resolve_dimension(&size))
            .collect()
    }
}

fn parse_expression(source: &str) -> Option<ast::Expr> {
    let parsed = parse(&format!("module m () {{\n    const VALUE = {source}\n}}\n"));
    if !parsed.errors().is_empty() {
        return None;
    }
    let module = parsed.tree().items().find_map(|item| match item {
        ast::Item::Module(module) => Some(module),
        _ => None,
    })?;
    module.body()?.stats().find_map(|stat| match stat {
        ast::Stat::Const(constant) => constant.value(),
        _ => None,
    })
}

#[derive(Default)]
struct AllowUnconnected {
    all: bool,
    ports: Vec<(String, TextRange)>,
}

fn module_name_range(instance: &ast::ModuleInst) -> text_size::TextRange {
    instance
        .module_name()
        .map(|name| name.syntax().text_range())
        .unwrap_or_else(|| instance.syntax().text_range())
}

fn parameter_width_compatible(
    array_sizes: &[u32],
    default_width: &Width,
    actual_width: &Width,
) -> bool {
    let parameter_width = if array_sizes.is_empty() {
        actual_width
    } else {
        let Some(width) = strip_instance_dimensions(actual_width, array_sizes) else {
            return false;
        };
        width
    };
    match default_width {
        Width::Array(_, element) => {
            Width::UnknownArray(element.clone()).can_assign(parameter_width)
        }
        _ => default_width.can_assign(parameter_width),
    }
}

fn instance_port_width(array_sizes: &[u32], port_width: &Width) -> Width {
    let mut sizes = array_sizes.to_vec();
    let width = if port_width == &Width::Bits(1) {
        sizes
            .pop()
            .map(Width::Bits)
            .unwrap_or_else(|| port_width.clone())
    } else {
        port_width.clone()
    };
    sizes
        .iter()
        .rev()
        .fold(width, |width, size| Width::Array(*size, Box::new(width)))
}

fn instance_array_port_compatible(
    array_sizes: &[u32],
    port_width: &Width,
    actual_width: &Width,
) -> bool {
    if array_sizes.is_empty() {
        return port_width.can_assign(actual_width);
    }
    if port_width == &Width::Bits(1) {
        let Some((last_size, prefix)) = array_sizes.split_last() else {
            return port_width.can_assign(actual_width);
        };
        let Some(actual) = strip_instance_dimensions(actual_width, prefix) else {
            return false;
        };
        let residual = match actual {
            Width::Bits(size) if *size == *last_size => Width::Bits(1),
            Width::Array(size, element) if *size == *last_size => (**element).clone(),
            _ => return false,
        };
        return port_width.can_assign(&residual);
    }
    let Some(actual) = strip_instance_dimensions(actual_width, array_sizes) else {
        return false;
    };
    port_width.can_assign(actual)
}

fn instance_parameter_envs(
    values: &[(String, ExprInfo)],
    parameters: &[ParameterEntry],
    connections: &HashMap<String, ConnectionEntry>,
    array_sizes: &[u32],
    globals: &crate::GlobalScope,
) -> Vec<Vec<(String, ExprInfo)>> {
    let mut envs = if array_sizes.is_empty() {
        vec![values.to_vec()]
    } else {
        let split_values: HashMap<_, _> = parameters
            .iter()
            .filter_map(|parameter| {
                let connection = connections.get(&parameter.name)?;
                if connection.inherited {
                    return None;
                }
                let value = values
                    .iter()
                    .find(|(name, _)| name == &parameter.name)?
                    .1
                    .clone();
                Some((
                    parameter.name.clone(),
                    split_instance_parameter(&value, array_sizes)?,
                ))
            })
            .collect();
        if let Some(instance_count) = split_values.values().next().map(Vec::len) {
            (0..instance_count)
                .map(|index| {
                    values
                        .iter()
                        .map(|(name, value)| {
                            let value = split_values
                                .get(name)
                                .and_then(|values| values.get(index))
                                .cloned()
                                .unwrap_or_else(|| value.clone());
                            (name.clone(), value)
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        } else {
            vec![values.to_vec()]
        }
    };

    // Re-evaluate omitted parameter defaults against earlier parameters in each
    // instance environment so dependent defaults (e.g. `DEPTH = WIDTH * 2`) use
    // the instance's overridden parameter values rather than the child's defaults.
    let has_overridden = !connections.is_empty();
    if has_overridden {
        for env in &mut envs {
            let mut scope = Scope::new(globals.clone());
            for (parameter, (_, value)) in parameters.iter().zip(env.iter_mut()) {
                if !connections.contains_key(&parameter.name)
                    && let Some(expr_text) = &parameter.default_expr
                    && let Some(expression) = parse_expression(expr_text)
                {
                    let mut diagnostics = Vec::new();
                    let evaluated = crate::eval::evaluate(&expression, &scope, &mut diagnostics);
                    if !evaluated.is_poisoned() {
                        *value = evaluated;
                    }
                }
                scope.add_param(parameter.name.clone(), value.clone());
            }
        }
    }

    envs
}

fn split_instance_parameter(value: &ExprInfo, array_sizes: &[u32]) -> Option<Vec<ExprInfo>> {
    fn split(value: &Value, array_sizes: &[u32]) -> Option<Vec<Value>> {
        let Some((size, remaining)) = array_sizes.split_first() else {
            return Some(vec![value.clone()]);
        };
        let Value::Array(values) = value else {
            return None;
        };
        if values.len() != *size as usize {
            return None;
        }
        values.iter().try_fold(Vec::new(), |mut all, value| {
            all.extend(split(value, remaining)?);
            Some(all)
        })
    }

    let constness = value.constness;
    split(&value.value, array_sizes).map(|values| {
        values
            .into_iter()
            .map(|value| ExprInfo::new(value, constness))
            .collect()
    })
}

fn strip_instance_dimensions<'a>(width: &'a Width, sizes: &[u32]) -> Option<&'a Width> {
    let mut width = width;
    for size in sizes {
        match width {
            Width::Array(actual_size, element) if actual_size == size => width = element,
            _ => return None,
        }
    }
    Some(width)
}
