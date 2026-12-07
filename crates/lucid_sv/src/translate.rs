use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use lucid_analysis::{
    Db, GlobalId, ModuleRef, ModuleTypes, Project, SourceFile, module_types, parse_file,
    project_index,
    value::{Constness, Value, Width},
};
use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use text_size::TextRange;

use crate::{
    ModuleName, SignalName, SvFile, Translation, module_name, parameter_name, signal_name,
    width::WExpr,
};

const UNSUPPORTED: &str = "T0001";
const INVALID_WIDTH: &str = "T0002";
type ConnectionValues = HashMap<String, String>;

pub fn translate(db: &dyn Db, project: Project) -> Translation {
    let index = project_index(db, project);
    let names = index
        .modules
        .iter()
        .filter_map(|(name, module)| match module {
            ModuleRef::Lucid(_) => Some((name.clone(), module_name(name))),
            ModuleRef::External(_) => None,
        })
        .collect::<HashMap<_, _>>();
    let global_names = index
        .globals
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<HashSet<_>>();
    let mut result = Translation::default();
    let (global_file, global_struct_types, global_diagnostics) =
        translate_globals(db, &index.globals, &global_names);
    if let Some(global_file) = global_file {
        result.files.push(global_file);
    }
    result.diagnostics.extend(global_diagnostics);
    for (name, module_ref) in &index.modules {
        let ModuleRef::Lucid(module) = module_ref else {
            continue;
        };
        let source = module.file(db);
        let parsed = parse_file(db, source);
        let Some(ast_module) = parsed.tree().items().find_map(|item| match item {
            ast::Item::Module(ast_module)
                if ast_module
                    .name()
                    .is_some_and(|module_name| module_name.text() == *name) =>
            {
                Some(ast_module)
            }
            _ => None,
        }) else {
            continue;
        };
        let facts = module_types(db, project, *module);
        let file_id = source.id(db);
        let param_names = ast_module
            .param_list()
            .map(|parameters| {
                parameters
                    .params()
                    .filter_map(|parameter| parameter.name().map(|name| name.text()))
                    .collect()
            })
            .unwrap_or_default();
        let mut struct_types = global_struct_types.clone();
        struct_types.extend(
            ast_module
                .body()
                .map(|body| body.stats().collect::<Vec<_>>())
                .into_iter()
                .flatten()
                .filter_map(|stat| match stat {
                    ast::Stat::Struct(structure) => {
                        let name = structure.name()?.text();
                        Some((name.clone(), format!("T_{name}")))
                    }
                    _ => None,
                })
                .collect::<HashMap<_, _>>(),
        );
        let struct_vars = ast_module
            .port_list()
            .map(|ports| ports.ports().collect::<Vec<_>>())
            .into_iter()
            .flatten()
            .filter_map(|port| {
                port.width()
                    .and_then(|width| width.struct_type())
                    .and_then(|_| port.name().map(|name| name.text()))
            })
            .chain(
                ast_module
                    .body()
                    .map(|body| body.stats().collect::<Vec<_>>())
                    .into_iter()
                    .flatten()
                    .filter_map(|stat| match stat {
                        ast::Stat::Sig(signal)
                            if signal
                                .width()
                                .is_some_and(|width| width.struct_type().is_some()) =>
                        {
                            signal.name().map(|name| name.text())
                        }
                        _ => None,
                    }),
            )
            .collect();
        let mut translator = ModuleTranslator {
            file_id,
            lucid_module: name.clone(),
            sv_module: names
                .get(name)
                .cloned()
                .unwrap_or_else(|| module_name(name)),
            types: facts,
            param_names,
            struct_types,
            global_names: global_names.clone(),
            struct_vars,
            module_names: &names,
            diagnostics: Vec::new(),
        };
        let text = translator.module(&ast_module);
        result.diagnostics.extend(translator.diagnostics);
        let sv_name = format!("{}.sv", module_name(name));
        let file_name = source.path(db).display().to_string();
        result.name_map.modules.push(ModuleName {
            lucid_module: name.clone(),
            lucid_file: file_name,
            sv_module: module_name(
                &ast_module
                    .name()
                    .map(|name| name.text())
                    .unwrap_or_default(),
            ),
            sv_file: sv_name.clone(),
            signals: module_signals(facts),
        });
        result.files.push(SvFile {
            name: sv_name,
            text,
        });
    }
    result.files.sort_by(|left, right| {
        let left_globals = left.name == "lucid_globals.sv";
        let right_globals = right.name == "lucid_globals.sv";
        right_globals
            .cmp(&left_globals)
            .then_with(|| left.name.cmp(&right.name))
    });
    result
}

fn module_signals(types: &ModuleTypes) -> Vec<SignalName> {
    let mut result = types
        .declarations
        .iter()
        .map(|declaration| SignalName {
            lucid_name: declaration.name.clone(),
            sv_name: signal_name(
                &declaration
                    .name
                    .split('.')
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            ),
            kind: format!("{:?}", declaration.kind),
            start: declaration.start,
            end: declaration.end,
        })
        .collect::<Vec<_>>();
    result.sort_by_key(|signal| (signal.start, signal.end, signal.lucid_name.clone()));
    result.dedup_by(|left, right| left.start == right.start && left.end == right.end);
    result
}

fn translate_globals(
    db: &dyn Db,
    globals: &[(String, GlobalId<'_>)],
    global_names: &HashSet<String>,
) -> (Option<SvFile>, HashMap<String, String>, Vec<Diagnostic>) {
    let mut entries: Vec<(String, SourceFile, ast::Global)> = Vec::new();
    let mut struct_types = HashMap::new();
    for (namespace, global_id) in globals {
        let source = global_id.file(db);
        let parsed = parse_file(db, source);
        let Some(global) = parsed.tree().items().find_map(|item| match item {
            ast::Item::Global(global)
                if global.name().is_some_and(|name| name.text() == *namespace) =>
            {
                Some(global)
            }
            _ => None,
        }) else {
            continue;
        };
        for stat in global.stats() {
            if let ast::GlobalStat::Struct(structure) = &stat
                && let Some(name) = structure.name().map(|name| name.text())
            {
                struct_types.insert(
                    format!("{namespace}.{name}"),
                    format!("T_{namespace}_{name}"),
                );
            }
        }
        entries.push((namespace.clone(), source, global));
    }
    if entries.is_empty() {
        return (None, struct_types, Vec::new());
    }
    let empty_types = ModuleTypes::default();
    let empty_modules = HashMap::new();
    let mut translator = ModuleTranslator {
        file_id: entries[0].1.id(db),
        lucid_module: "lucid_globals".to_owned(),
        sv_module: "lucid_globals".to_owned(),
        types: &empty_types,
        param_names: HashSet::new(),
        struct_types: struct_types.clone(),
        global_names: global_names.clone(),
        struct_vars: HashSet::new(),
        module_names: &empty_modules,
        diagnostics: Vec::new(),
    };
    let mut output = String::from("package lucid_globals;\n");
    for (namespace, _, global) in entries {
        for stat in global.stats() {
            match stat {
                ast::GlobalStat::Const(constant) => {
                    let name = constant.name().map(|name| name.text()).unwrap_or_default();
                    let value = constant
                        .value()
                        .map(|value| translator.expression(&value))
                        .unwrap_or_else(|| "'x".to_owned());
                    output.push_str(&format!("    localparam G_{namespace}_{name} = {value};\n"));
                }
                ast::GlobalStat::Enum(enum_dec) => {
                    let name = enum_dec.name().map(|name| name.text()).unwrap_or_default();
                    for (index, variant) in enum_dec.variants().enumerate() {
                        output.push_str(&format!(
                            "    localparam integer G_{namespace}_{name}_{} = {index};\n",
                            variant.text()
                        ));
                    }
                }
                ast::GlobalStat::Struct(structure) => {
                    let name = structure.name().map(|name| name.text()).unwrap_or_default();
                    if let Some(sv_name) = struct_types.get(&format!("{namespace}.{name}")) {
                        translator.struct_declaration_as(&mut output, &structure, sv_name);
                    }
                }
            }
        }
    }
    output.push_str("endpackage\n");
    (
        Some(SvFile {
            name: "lucid_globals.sv".to_owned(),
            text: output,
        }),
        struct_types,
        translator.diagnostics,
    )
}

struct ModuleTranslator<'a> {
    file_id: alchitry_diagnostics::FileId,
    lucid_module: String,
    sv_module: String,
    types: &'a ModuleTypes,
    param_names: HashSet<String>,
    struct_types: HashMap<String, String>,
    global_names: HashSet<String>,
    struct_vars: HashSet<String>,
    module_names: &'a HashMap<String, String>,
    diagnostics: Vec<Diagnostic>,
}

impl ModuleTranslator<'_> {
    fn module(&mut self, module: &ast::Module) -> String {
        let body = module.body();
        let mut output = String::new();
        if let Some(body) = &body {
            for structure in body.stats().filter_map(|stat| match stat {
                ast::Stat::Struct(structure) => Some(structure),
                _ => None,
            }) {
                self.struct_declaration(&mut output, &structure);
            }
        }
        output.push_str(&format!("module {}", self.sv_module));
        let params = module
            .param_list()
            .map(|parameters| parameters.params().collect::<Vec<_>>())
            .unwrap_or_default();
        if !params.is_empty() {
            output.push_str(" #(\n");
            for (index, parameter) in params.iter().enumerate() {
                let name = parameter
                    .name()
                    .map(|name| parameter_name(&self.lucid_module, &name.text()))
                    .unwrap_or_else(|| "_MP_missing".to_owned());
                let default = parameter
                    .default()
                    .and_then(|default| default.expr())
                    .map(|expression| self.expression(&expression))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!(
                    "    parameter {name} = {default}{}\n",
                    if index + 1 == params.len() { "" } else { "," }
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
            let (ty, unpacked) =
                self.declaration_type(port.width(), port.is_signed(), port.syntax().text_range());
            output.push_str(&format!(
                "    {direction} {ty} {}{unpacked}{}\n",
                signal_name(&[name]),
                if index + 1 == ports.len() { "" } else { "," }
            ));
        }
        output.push_str(");\n");
        if let Some(body) = body {
            for stat in body.stats() {
                self.declaration_or_behavior(&mut output, stat);
            }
        }
        output.push_str("endmodule\n");
        output
    }

    fn declaration_or_behavior(&mut self, output: &mut String, stat: ast::Stat) {
        match stat {
            ast::Stat::Sig(signal) => {
                let name = signal.name().map(|name| name.text()).unwrap_or_default();
                let (ty, unpacked) = self.declaration_type(
                    signal.width(),
                    signal.is_signed(),
                    signal.syntax().text_range(),
                );
                output.push_str(&format!("    {ty} {}{unpacked}", signal_name(&[name])));
                if let Some(initializer) = signal.init() {
                    output.push_str(&format!(" = {}", self.expression(&initializer)));
                }
                output.push_str(";\n");
            }
            ast::Stat::Const(constant) => {
                let name = constant.name().map(|name| name.text()).unwrap_or_default();
                let value = constant
                    .value()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!(
                    "    localparam {} = {value};\n",
                    signal_name(&[name])
                ));
            }
            ast::Stat::Enum(enum_dec) => {
                let name = enum_dec.name().map(|name| name.text()).unwrap_or_default();
                for (index, variant) in enum_dec.variants().enumerate() {
                    output.push_str(&format!(
                        "    localparam integer {} = {index};\n",
                        signal_name(&[format!("{name}_{}", variant.text())])
                    ));
                }
            }
            ast::Stat::Dff(dff) => {
                self.dff(
                    output,
                    &dff,
                    &ConnectionValues::new(),
                    &ConnectionValues::new(),
                );
            }
            ast::Stat::Always(always) => {
                output.push_str("    always_comb begin\n");
                if let Some(block) = always.block() {
                    self.block(output, &block, 2);
                }
                output.push_str("    end\n");
            }
            ast::Stat::ModuleInst(instance) => {
                self.instance(
                    output,
                    &instance,
                    &ConnectionValues::new(),
                    &ConnectionValues::new(),
                );
            }
            ast::Stat::AssignBlock(block) => self.assign_block(
                output,
                &block,
                &ConnectionValues::new(),
                &ConnectionValues::new(),
            ),
            ast::Stat::Struct(_) => {}
        }
    }

    fn struct_declaration(&mut self, output: &mut String, structure: &ast::StructDec) {
        let name = structure.name().map(|name| name.text()).unwrap_or_default();
        let sv_name = self
            .struct_types
            .get(&name)
            .cloned()
            .unwrap_or_else(|| format!("T_{name}"));
        self.struct_declaration_as(output, structure, &sv_name);
    }

    fn struct_declaration_as(
        &mut self,
        output: &mut String,
        structure: &ast::StructDec,
        sv_name: &str,
    ) {
        output.push_str("typedef struct packed {\n");
        for member in structure.members() {
            let member_name = member.name().map(|name| name.text()).unwrap_or_default();
            let (ty, unpacked) = self.declaration_type(
                member.width(),
                member.is_signed(),
                member.syntax().text_range(),
            );
            output.push_str(&format!("    {ty} {member_name}{unpacked};\n"));
        }
        output.push_str(&format!("}} {sv_name};\n\n"));
    }

    fn dff(
        &mut self,
        output: &mut String,
        dff: &ast::DffDec,
        inherited_ports: &ConnectionValues,
        inherited_params: &ConnectionValues,
    ) {
        let name = dff.name().map(|name| name.text()).unwrap_or_default();
        let (ty, _) =
            self.declaration_type(dff.width(), dff.is_signed(), dff.syntax().text_range());
        let q = signal_name(&[name.clone(), "q".to_owned()]);
        let d = signal_name(&[name.clone(), "d".to_owned()]);
        output.push_str(&format!("    {ty} {q};\n"));
        output.push_str(&format!("    {ty} {d};\n"));
        let (params, ports) = dff
            .inst_cons()
            .map(|connections| {
                self.connection_values(connections.connections(), inherited_ports, inherited_params)
            })
            .unwrap_or_else(|| (inherited_params.clone(), inherited_ports.clone()));
        let Some(clock) = ports.get("clk").cloned() else {
            self.unsupported(
                dff.syntax().text_range(),
                "A dff without a clock cannot be translated",
            );
            return;
        };
        let async_reset = ports.get("arst").cloned();
        let reset = async_reset.clone().or_else(|| ports.get("rst").cloned());
        let init = params.get("INIT").cloned();
        if let Some(async_reset) = async_reset {
            output.push_str(&format!(
                "    always_ff @(posedge {clock} or posedge {async_reset}) begin\n"
            ));
        } else {
            output.push_str(&format!("    always_ff @(posedge {clock}) begin\n"));
        }
        if let Some(reset) = reset {
            output.push_str(&format!(
                "        if ({reset}) {q} <= {};\n",
                init.unwrap_or_else(|| "'0".to_owned())
            ));
            output.push_str(&format!("        else {q} <= {d};\n"));
        } else {
            output.push_str(&format!("        {q} <= {d};\n"));
        }
        output.push_str("    end\n");
    }

    fn instance(
        &mut self,
        output: &mut String,
        instance: &ast::ModuleInst,
        inherited_ports: &ConnectionValues,
        inherited_params: &ConnectionValues,
    ) {
        let module = instance
            .module_name()
            .map(|name| name.text())
            .unwrap_or_default();
        let instance_name = instance.name().map(|name| name.text()).unwrap_or_default();
        let sv_module = self
            .module_names
            .get(&module)
            .cloned()
            .unwrap_or_else(|| module.clone());
        let (params, ports) = instance
            .inst_cons()
            .map(|connections| {
                self.connection_values(connections.connections(), inherited_ports, inherited_params)
            })
            .unwrap_or_else(|| (inherited_params.clone(), inherited_ports.clone()));
        output.push_str(&format!("    {sv_module}"));
        if !params.is_empty() {
            output.push_str(" #(\n");
            for (index, (param, value)) in params.iter().enumerate() {
                let name = parameter_name(&module, param);
                output.push_str(&format!(
                    "        .{name}({value}){}\n",
                    if index + 1 == params.len() { "" } else { "," }
                ));
            }
            output.push_str("    )");
        }
        let array_range = instance
            .array_sizes()
            .filter_map(|size| size.expr())
            .filter_map(|size| WExpr::from_expr(&size))
            .map(|size| {
                format!(
                    " [0:{}-1]",
                    size.to_sv_with_params(&self.lucid_module, &self.param_names)
                )
            })
            .collect::<String>();
        output.push_str(&format!(
            " {}{array_range} (\n",
            signal_name(&[instance_name])
        ));
        for (index, (name, value)) in ports.iter().enumerate() {
            output.push_str(&format!(
                "        .{name}({value}){}\n",
                if index + 1 == ports.len() { "" } else { "," }
            ));
        }
        output.push_str("    );\n");
    }

    fn assign_block(
        &mut self,
        output: &mut String,
        block: &ast::AssignBlock,
        inherited_ports: &ConnectionValues,
        inherited_params: &ConnectionValues,
    ) {
        let (params, ports) = block
            .con_list()
            .map(|connections| {
                self.connection_values(connections.connections(), inherited_ports, inherited_params)
            })
            .unwrap_or_else(|| (inherited_params.clone(), inherited_ports.clone()));
        for instance in block.module_instances() {
            self.instance(output, &instance, &ports, &params);
        }
        for dff in block.dff_declarations() {
            self.dff(output, &dff, &ports, &params);
        }
        for nested in block.nested_blocks() {
            self.assign_block(output, &nested, &ports, &params);
        }
    }

    fn connection_values(
        &mut self,
        connections: impl Iterator<Item = ast::Connection>,
        inherited_ports: &ConnectionValues,
        inherited_params: &ConnectionValues,
    ) -> (ConnectionValues, ConnectionValues) {
        let mut ports = inherited_ports.clone();
        let mut params = inherited_params.clone();
        for connection in connections {
            match connection {
                ast::Connection::Sig(connection) => {
                    let Some(name) = connection.name().map(|name| name.text()) else {
                        continue;
                    };
                    let value = if connection.has_parens() {
                        connection
                            .value()
                            .map(|value| self.expression(&value))
                            .unwrap_or_default()
                    } else {
                        signal_name(std::slice::from_ref(&name))
                    };
                    ports.insert(name, value);
                }
                ast::Connection::Param(connection) => {
                    let Some(name) = connection.name().map(|name| name.text()) else {
                        continue;
                    };
                    let value = if connection.has_parens() {
                        connection
                            .value()
                            .map(|value| self.expression(&value))
                            .unwrap_or_else(|| "'x".to_owned())
                    } else {
                        signal_name(std::slice::from_ref(&name))
                    };
                    params.insert(name, value);
                }
            }
        }
        (params, ports)
    }

    fn block(&mut self, output: &mut String, block: &ast::Block, indent: usize) {
        for statement in block.statements() {
            self.always_stat(output, statement, indent);
        }
    }

    fn always_stat(&mut self, output: &mut String, statement: ast::AlwaysStat, indent: usize) {
        let padding = "    ".repeat(indent);
        match statement {
            ast::AlwaysStat::Assign(assign) => {
                let target = assign
                    .target()
                    .map(|signal| self.signal(&signal, false))
                    .unwrap_or_default();
                let value = assign
                    .value()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!("{padding}{target} = {value};\n"));
            }
            ast::AlwaysStat::If(if_stat) => {
                let condition = if_stat
                    .condition()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "1'bx".to_owned());
                output.push_str(&format!("{padding}if ({condition}) begin\n"));
                if let Some(block) = if_stat.then_block() {
                    self.block(output, &block, indent + 1);
                }
                if let Some(otherwise) = if_stat.else_stat() {
                    if let Some(next) = otherwise.if_stat() {
                        output.push_str(&format!("{padding}end else "));
                        self.if_stat(output, &next, indent);
                    } else if let Some(block) = otherwise.block() {
                        output.push_str(&format!("{padding}end else begin\n"));
                        self.block(output, &block, indent + 1);
                        output.push_str(&format!("{padding}end\n"));
                    }
                } else {
                    output.push_str(&format!("{padding}end\n"));
                }
            }
            ast::AlwaysStat::Case(case) => {
                let value = case
                    .expr()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                output.push_str(&format!("{padding}case ({value})\n"));
                for element in case.elements() {
                    let label = if element.is_default() {
                        "default".to_owned()
                    } else {
                        element
                            .expr()
                            .map(|value| self.expression(&value))
                            .unwrap_or_else(|| "'x".to_owned())
                    };
                    output.push_str(&format!("{padding}    {label}: begin\n"));
                    if let Some(block) = element.block() {
                        for statement in block.statements() {
                            self.always_stat(output, statement, indent + 2);
                        }
                    }
                    output.push_str(&format!("{padding}    end\n"));
                }
                output.push_str(&format!("{padding}endcase\n"));
            }
            ast::AlwaysStat::Repeat(repeat) => self.repeat(output, &repeat, indent),
            ast::AlwaysStat::Function(function) => {
                if let Some(call) = function.call() {
                    let value = self.expression(&ast::Expr::FunctionCall(call));
                    output.push_str(&format!("{padding}{value};\n"));
                }
            }
            ast::AlwaysStat::Sig(signal) => {
                let name = signal.name().map(|name| name.text()).unwrap_or_default();
                let (ty, unpacked) = self.declaration_type(
                    signal.width(),
                    signal.is_signed(),
                    signal.syntax().text_range(),
                );
                output.push_str(&format!(
                    "{padding}{ty} {}{unpacked};\n",
                    signal_name(&[name])
                ));
            }
        }
    }

    fn if_stat(&mut self, output: &mut String, if_stat: &ast::IfStat, indent: usize) {
        let padding = "    ".repeat(indent);
        let condition = if_stat
            .condition()
            .map(|value| self.expression(&value))
            .unwrap_or_else(|| "1'bx".to_owned());
        output.push_str(&format!("if ({condition}) begin\n"));
        if let Some(block) = if_stat.then_block() {
            self.block(output, &block, indent + 1);
        }
        if let Some(otherwise) = if_stat.else_stat() {
            if let Some(next) = otherwise.if_stat() {
                output.push_str(&format!("{padding}end else "));
                self.if_stat(output, &next, indent);
            } else if let Some(block) = otherwise.block() {
                output.push_str(&format!("{padding}end else begin\n"));
                self.block(output, &block, indent + 1);
                output.push_str(&format!("{padding}end\n"));
            }
        } else {
            output.push_str(&format!("{padding}end\n"));
        }
    }

    fn repeat(&mut self, output: &mut String, repeat: &ast::RepeatStat, indent: usize) {
        let expressions = repeat.expressions().collect::<Vec<_>>();
        if expressions.is_empty() {
            return;
        }
        let loop_name = if expressions.len() > 1 {
            match &expressions[0] {
                ast::Expr::Signal(signal) => signal.name().map(|name| signal_name(&[name.text()])),
                _ => None,
            }
        } else {
            None
        };
        let count = self.expression(&expressions[usize::from(loop_name.is_some())]);
        let start = expressions
            .get(2)
            .map(|value| self.expression(value))
            .unwrap_or_else(|| "0".to_owned());
        let step = expressions
            .get(3)
            .map(|value| self.expression(value))
            .unwrap_or_else(|| "1".to_owned());
        let variable = loop_name.unwrap_or_else(|| {
            format!(
                "_repeat_{}",
                u32::from(repeat.syntax().text_range().start())
            )
        });
        let padding = "    ".repeat(indent);
        let counter = format!("{variable}_n");
        output.push_str(&format!("{padding}for (integer {variable} = {start}, {counter} = 0; {counter} < {count}; {variable} = {variable} + ({step}), {counter} = {counter} + 1) begin\n"));
        if let Some(block) = repeat.block() {
            self.block(output, &block, indent + 1);
        }
        output.push_str(&format!("{padding}end\n"));
    }

    fn expression(&mut self, expression: &ast::Expr) -> String {
        if let Some(info) = self.expression_info(expression)
            && matches!(info.info.constness, Constness::Constant | Constness::Known)
            && let Value::Bits(bits) = &info.info.value
        {
            let digits = bits
                .bits
                .iter()
                .rev()
                .map(|bit| bit.as_char())
                .collect::<String>();
            let signed = if bits.signed { "s" } else { "" };
            return format!("{}'{signed}b{digits}", bits.width());
        }
        match expression {
            ast::Expr::Signal(signal) => self.signal(signal, true),
            ast::Expr::Literal(literal) => literal
                .token()
                .map(|token| {
                    if token.kind() == lucid_syntax::SyntaxKind::INT {
                        let text = token.text().replace('_', "");
                        let width = self
                            .expression_info(expression)
                            .and_then(|info| match info.info.width() {
                                Width::Bits(width) => Some(width),
                                _ => None,
                            })
                            .or_else(|| {
                                BigInt::parse_bytes(text.as_bytes(), 10)
                                    .map(|value| value.bits().max(1) as u32)
                            })
                            .unwrap_or(32);
                        format!("{width}'d{text}")
                    } else {
                        translate_literal(token.text(), token.kind())
                    }
                })
                .unwrap_or_else(|| "'x".to_owned()),
            ast::Expr::Group(group) => group
                .expr()
                .map(|value| format!("({})", self.expression(&value)))
                .unwrap_or_else(|| "'x".to_owned()),
            ast::Expr::Prefix(prefix) => {
                let operator = prefix
                    .op()
                    .map(|op| match op {
                        ast::PrefixOp::Invert => "~",
                        ast::PrefixOp::Not => "!",
                        ast::PrefixOp::Negate => "-",
                        ast::PrefixOp::ReduceOr => "|",
                        ast::PrefixOp::ReduceAnd => "&",
                        ast::PrefixOp::ReduceXor => "^",
                    })
                    .unwrap_or("");
                let operand = prefix
                    .expr()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let result = format!("{operator}({operand})");
                match prefix.op() {
                    Some(ast::PrefixOp::Invert) => self.cast_to_lucid_width(expression, &result),
                    Some(ast::PrefixOp::Negate) => {
                        let result = self.cast_to_lucid_width(expression, &result);
                        format!("$signed({result})")
                    }
                    _ => result,
                }
            }
            ast::Expr::Bin(binary) => {
                let left = binary
                    .lhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let right = binary
                    .rhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                let operator = binary
                    .op()
                    .map(|op| match op {
                        ast::BinOp::Multiply => "*",
                        ast::BinOp::Divide => "/",
                        ast::BinOp::Add => "+",
                        ast::BinOp::Subtract => "-",
                        ast::BinOp::ShiftRight => ">>",
                        ast::BinOp::ShiftLeft => "<<",
                        ast::BinOp::ShiftRightArithmetic => ">>>",
                        ast::BinOp::ShiftLeftArithmetic => "<<<",
                        ast::BinOp::BitAnd => "&",
                        ast::BinOp::BitXor => "^",
                        ast::BinOp::BitOr => "|",
                        ast::BinOp::LessThan => "<",
                        ast::BinOp::GreaterThan => ">",
                        ast::BinOp::Equal => "==",
                        ast::BinOp::NotEqual => "!=",
                        ast::BinOp::GreaterEqual => ">=",
                        ast::BinOp::LessEqual => "<=",
                        ast::BinOp::LogicalAnd => "&&",
                        ast::BinOp::LogicalOr => "||",
                    })
                    .unwrap_or("+");
                let result = format!("({left} {operator} {right})");
                if matches!(
                    binary.op(),
                    Some(
                        ast::BinOp::Multiply
                            | ast::BinOp::Divide
                            | ast::BinOp::Add
                            | ast::BinOp::Subtract
                            | ast::BinOp::ShiftRight
                            | ast::BinOp::ShiftLeft
                            | ast::BinOp::ShiftRightArithmetic
                            | ast::BinOp::ShiftLeftArithmetic
                    )
                ) {
                    self.cast_to_lucid_width(expression, &result)
                } else {
                    result
                }
            }
            ast::Expr::Ternary(ternary) => {
                let condition = ternary
                    .condition()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "1'bx".to_owned());
                let then_expr = ternary.then_expr();
                let else_expr = ternary.else_expr();
                let then_signed = then_expr
                    .as_ref()
                    .is_some_and(|value| self.expression_signed(value));
                let else_signed = else_expr
                    .as_ref()
                    .is_some_and(|value| self.expression_signed(value));
                let mut then_value = then_expr
                    .as_ref()
                    .map(|value| self.expression(value))
                    .unwrap_or_else(|| "'x".to_owned());
                let mut else_value = else_expr
                    .as_ref()
                    .map(|value| self.expression(value))
                    .unwrap_or_else(|| "'x".to_owned());
                if then_signed != else_signed {
                    if then_signed {
                        then_value = format!("$unsigned({then_value})");
                    } else {
                        else_value = format!("$unsigned({else_value})");
                    }
                } else if then_signed && let Some(width) = self.expression_width(expression) {
                    let then_width = then_expr
                        .as_ref()
                        .and_then(|value| self.expression_width(value));
                    let else_width = else_expr
                        .as_ref()
                        .and_then(|value| self.expression_width(value));
                    if then_width.as_deref() != Some(width.as_str()) {
                        then_value = self.cast_to_lucid_width(expression, &then_value);
                    }
                    if else_width.as_deref() != Some(width.as_str()) {
                        else_value = self.cast_to_lucid_width(expression, &else_value);
                    }
                }
                format!("({condition} ? {then_value} : {else_value})")
            }
            ast::Expr::Concat(concat) => {
                let elements = concat
                    .elements()
                    .map(|value| self.expression(&value))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{{elements}}}")
            }
            ast::Expr::Dup(dup) => {
                let count = dup
                    .lhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "1".to_owned());
                let value = dup
                    .rhs()
                    .map(|value| self.expression(&value))
                    .unwrap_or_else(|| "'x".to_owned());
                format!("{{{count}{{{value}}}}}")
            }
            ast::Expr::Array(array) => {
                let elements = array
                    .elements()
                    .map(|value| self.expression(&value))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("'{{{elements}}}")
            }
            ast::Expr::FunctionCall(call) => {
                let result = self.function(call);
                if matches!(
                    call.function_id().as_ref().map(|name| name.text()),
                    Some("$clog2" | "$width")
                ) {
                    let sized = self.cast_to_lucid_width(expression, &result);
                    format!("$unsigned({sized})")
                } else {
                    result
                }
            }
            ast::Expr::StructConst(struct_const) => {
                let members = struct_const
                    .members()
                    .filter_map(|member| {
                        Some(format!(
                            "{}: {}",
                            member.name()?.text(),
                            self.expression(&member.value()?)
                        ))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("'{{{members}}}")
            }
        }
    }

    fn function(&mut self, call: &ast::FunctionCall) -> String {
        let name = call
            .function_id()
            .map(|id| id.text().to_owned())
            .unwrap_or_else(|| "$unknown".to_owned());
        let args = call
            .args()
            .map(|value| self.expression(&value))
            .collect::<Vec<_>>();
        match (name.as_str(), args.as_slice()) {
            ("$is_sim", []) => "1'b0".to_owned(),
            ("$reverse", [value]) => format!("{{<<{{{value}}}}}"),
            ("$resize", [value, width]) => {
                let width = call
                    .args()
                    .nth(1)
                    .and_then(|width| WExpr::from_expr(&width))
                    .map(|width| width.to_sv_with_params(&self.lucid_module, &self.param_names))
                    .unwrap_or_else(|| width.clone());
                format!("{width}'({value})")
            }
            ("$width", [value]) => format!("$bits({value})"),
            ("$width", [value, _dimension]) => {
                let dimension = call
                    .args()
                    .nth(1)
                    .and_then(|dimension| WExpr::from_expr(&dimension))
                    .map(|dimension| {
                        format!(
                            "({} + 1)",
                            dimension.to_sv_with_params(&self.lucid_module, &self.param_names)
                        )
                    })
                    .unwrap_or_else(|| "1".to_owned());
                format!("$size({value}, {dimension})")
            }
            ("$cdiv", [numerator, denominator]) => {
                format!("((({numerator}) + ({denominator}) - 1) / ({denominator}))")
            }
            ("$pow", [base, exponent]) => format!("(({base}) ** ({exponent}))"),
            ("$build" | "$flatten" | "$fixed_point" | "$c_fixed_point" | "$f_fixed_point", _) => {
                self.unsupported(
                    call.syntax().text_range(),
                    "This Lucid built-in requires value- or dimension-specific SystemVerilog lowering",
                );
                "'0".to_owned()
            }
            ("$tick" | "$silent_tick" | "$assert" | "$print", _) => {
                self.unsupported(
                    call.syntax().text_range(),
                    "Lucid testbench-only system functions are unsupported",
                );
                "'0".to_owned()
            }
            _ => format!("{name}({})", args.join(", ")),
        }
    }

    fn expression_info(&self, expression: &ast::Expr) -> Option<&lucid_analysis::ExpressionType> {
        let range = expression.syntax().text_range();
        self.types.expressions.iter().find(|info| {
            info.start == u32::from(range.start()) && info.end == u32::from(range.end())
        })
    }

    fn expression_signed(&self, expression: &ast::Expr) -> bool {
        if let Some(info) = self.expression_info(expression)
            && let Value::Bits(bits) = &info.info.value
        {
            return bits.signed;
        }
        match expression {
            ast::Expr::Signal(signal) => {
                let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                signal.bit_selection().is_none()
                    && self.types.declarations.iter().any(|declaration| {
                        declaration.name == names.join(".") && declaration.signed
                    })
            }
            ast::Expr::Group(group) => group
                .expr()
                .is_some_and(|value| self.expression_signed(&value)),
            ast::Expr::Prefix(prefix) => match prefix.op() {
                Some(ast::PrefixOp::Invert) => prefix
                    .expr()
                    .is_some_and(|value| self.expression_signed(&value)),
                Some(ast::PrefixOp::Negate) => true,
                _ => false,
            },
            ast::Expr::Bin(binary) => match binary.op() {
                Some(
                    ast::BinOp::ShiftRight
                    | ast::BinOp::ShiftLeft
                    | ast::BinOp::ShiftRightArithmetic
                    | ast::BinOp::ShiftLeftArithmetic,
                ) => binary
                    .lhs()
                    .is_some_and(|value| self.expression_signed(&value)),
                Some(
                    ast::BinOp::Multiply
                    | ast::BinOp::Divide
                    | ast::BinOp::Add
                    | ast::BinOp::Subtract
                    | ast::BinOp::BitAnd
                    | ast::BinOp::BitXor
                    | ast::BinOp::BitOr,
                ) => {
                    binary
                        .lhs()
                        .is_some_and(|value| self.expression_signed(&value))
                        && binary
                            .rhs()
                            .is_some_and(|value| self.expression_signed(&value))
                }
                _ => false,
            },
            ast::Expr::Ternary(ternary) => {
                ternary
                    .then_expr()
                    .is_some_and(|value| self.expression_signed(&value))
                    && ternary
                        .else_expr()
                        .is_some_and(|value| self.expression_signed(&value))
            }
            ast::Expr::FunctionCall(call) => {
                match call.function_id().as_ref().map(|name| name.text()) {
                    Some("$signed") => true,
                    Some("$unsigned") => false,
                    Some("$resize" | "$reverse") => call
                        .args()
                        .next()
                        .is_some_and(|value| self.expression_signed(&value)),
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn cast_to_lucid_width(&mut self, expression: &ast::Expr, value: &str) -> String {
        let Some(width) = self.expression_width(expression) else {
            return value.to_owned();
        };
        format!("{width}'({value})")
    }

    fn expression_width(&mut self, expression: &ast::Expr) -> Option<String> {
        if let ast::Expr::FunctionCall(call) = expression
            && matches!(
                call.function_id().as_ref().map(|name| name.text()),
                Some("$clog2" | "$width")
            )
        {
            let value = self.function(call);
            return Some(minimum_unsigned_width(&value));
        }
        if let Some(info) = self.expression_info(expression) {
            match info.info.width() {
                Width::Bits(width) if width > 0 => return Some(width.to_string()),
                Width::Unknown => {}
                _ => return None,
            }
        }
        self.symbolic_width(expression)
    }

    fn symbolic_width(&mut self, expression: &ast::Expr) -> Option<String> {
        match expression {
            ast::Expr::Literal(literal) => literal
                .token()
                .and_then(|token| literal_width(token.text(), token.kind())),
            ast::Expr::Signal(signal) => {
                let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                let value = match names.as_slice() {
                    [parameter] if self.param_names.contains(parameter) => {
                        parameter_name(&self.lucid_module, parameter)
                    }
                    [namespace, name] if self.global_names.contains(namespace) => {
                        format!("lucid_globals::G_{namespace}_{name}")
                    }
                    _ => signal_name(&names),
                };
                let selection = signal
                    .bit_selection()
                    .map(|selection| self.selection(&selection))
                    .unwrap_or_default();
                Some(format!("$bits({value}{selection})"))
            }
            ast::Expr::Group(group) => self.expression_width(&group.expr()?),
            ast::Expr::Prefix(prefix) => self.expression_width(&prefix.expr()?),
            ast::Expr::Bin(binary) => {
                let left = self.expression_width(&binary.lhs()?)?;
                let right = self.expression_width(&binary.rhs()?)?;
                Some(match binary.op()? {
                    ast::BinOp::Add | ast::BinOp::Subtract => {
                        format!("({} + 1)", symbolic_max(&left, &right))
                    }
                    ast::BinOp::Multiply => format!("({left} + {right})"),
                    ast::BinOp::Divide
                    | ast::BinOp::ShiftRight
                    | ast::BinOp::ShiftRightArithmetic => left,
                    ast::BinOp::ShiftLeft | ast::BinOp::ShiftLeftArithmetic => {
                        let amount = self
                            .expression_info(&binary.rhs()?)
                            .and_then(|info| info.info.value.integer())
                            .and_then(|value| value.to_u32());
                        amount
                            .map(|amount| format!("({left} + {amount})"))
                            .unwrap_or(left)
                    }
                    _ => symbolic_max(&left, &right),
                })
            }
            ast::Expr::Ternary(ternary) => Some(symbolic_max(
                &self.expression_width(&ternary.then_expr()?)?,
                &self.expression_width(&ternary.else_expr()?)?,
            )),
            ast::Expr::FunctionCall(call) => {
                let args = call.args().collect::<Vec<_>>();
                match (call.function_id()?.text(), args.as_slice()) {
                    ("$signed" | "$unsigned" | "$reverse", [value]) => self.expression_width(value),
                    ("$resize", [_, width]) => self
                        .expression_info(width)
                        .and_then(|info| info.info.value.integer())
                        .and_then(|value| value.to_u32())
                        .map(|width| width.to_string()),
                    ("$clog2" | "$width", _) => {
                        let value = self.function(call);
                        Some(minimum_unsigned_width(&value))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn signal(&mut self, signal: &ast::Signal, read: bool) -> String {
        let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
        let mut value = if names.len() >= 2 && self.global_names.contains(&names[0]) {
            let name = format!("G_{}", names[1..].join("_"));
            format!("lucid_globals::{name}")
        } else if let [base, members @ ..] = names.as_slice()
            && !members.is_empty()
            && self.struct_vars.contains(base)
        {
            format!(
                "{}.{}",
                signal_name(std::slice::from_ref(base)),
                members.join(".")
            )
        } else if let [parameter] = names.as_slice()
            && self.param_names.contains(parameter)
        {
            parameter_name(&self.lucid_module, parameter)
        } else {
            signal_name(&names)
        };
        if let Some(selection) = signal.bit_selection() {
            value.push_str(&self.selection(&selection));
        }
        if read
            && self
                .types
                .declarations
                .iter()
                .any(|declaration| declaration.name == names.join(".") && declaration.signed)
        {
            value = format!("$signed({value})");
        }
        value
    }

    fn selection(&mut self, selection: &ast::BitSelection) -> String {
        let mut result = String::new();
        for child in selection.syntax().children() {
            if let Some(index) = ast::ArrayIndex::cast(child.clone()) {
                if let Some(expression) = index.expr() {
                    result.push('[');
                    result.push_str(&self.expression(&expression));
                    result.push(']');
                }
            } else if let Some(selector) = ast::BitSelectorConst::cast(child.clone()) {
                let expressions = selector.exprs().collect::<Vec<_>>();
                if let [high, low] = expressions.as_slice() {
                    result.push('[');
                    result.push_str(&self.expression(high));
                    result.push(':');
                    result.push_str(&self.expression(low));
                    result.push(']');
                }
            } else if let Some(selector) = ast::BitSelectorFixWidth::cast(child) {
                let expressions = selector.exprs().collect::<Vec<_>>();
                if let [start, width] = expressions.as_slice() {
                    result.push('[');
                    result.push_str(&self.expression(start));
                    result.push_str(
                        &selector
                            .direction()
                            .map(|direction| direction.text().to_string())
                            .unwrap_or_else(|| "+".to_owned()),
                    );
                    result.push(':');
                    result.push_str(&self.expression(width));
                    result.push(']');
                }
            }
        }
        result
    }

    fn declaration_type(
        &mut self,
        width: Option<ast::SignalWidth>,
        signed: bool,
        range: TextRange,
    ) -> (String, String) {
        let Some(width) = width else {
            return (
                format!("logic{}", if signed { " signed" } else { "" }),
                String::new(),
            );
        };
        let base_type = width
            .struct_type()
            .and_then(|struct_type| {
                let names = struct_type
                    .names()
                    .map(|name| name.text())
                    .collect::<Vec<_>>();
                let name = names.last()?;
                let key = if names.len() > 1 && self.global_names.contains(&names[0]) {
                    format!("{}.{}", names[0], name)
                } else {
                    name.clone()
                };
                Some(
                    self.struct_types
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| format!("T_{key}")),
                )
            })
            .unwrap_or_else(|| format!("logic{}", if signed { " signed" } else { "" }));
        let dimensions = width.array_sizes().collect::<Vec<_>>();
        if dimensions.is_empty() {
            return (base_type, String::new());
        }
        let packed = dimensions
            .last()
            .and_then(|dimension| dimension.expr())
            .and_then(|expression| WExpr::from_expr(&expression));
        let packed = packed.map(|width| {
            format!(
                " [{}-1:0]",
                width.to_sv_with_params(&self.lucid_module, &self.param_names)
            )
        });
        if packed.is_none() {
            self.diagnostics.push(Diagnostic {
                severity: Severity::Error,
                code: INVALID_WIDTH,
                message:
                    "Signal width cannot be represented as a parameterized SystemVerilog expression"
                        .to_owned(),
                file: self.file_id,
                range,
                labels: Vec::new(),
                notes: Vec::new(),
                origin: Origin::Translator,
            });
        }
        let unpacked = dimensions
            .iter()
            .take(dimensions.len().saturating_sub(1))
            .filter_map(|dimension| dimension.expr())
            .filter_map(|expression| WExpr::from_expr(&expression))
            .map(|size| {
                format!(
                    " [0:{}-1]",
                    size.to_sv_with_params(&self.lucid_module, &self.param_names)
                )
            })
            .collect::<String>();
        (
            format!("{base_type}{}", packed.unwrap_or_default()),
            unpacked,
        )
    }

    fn unsupported(&mut self, range: TextRange, message: &str) {
        self.diagnostics.push(Diagnostic {
            severity: Severity::Error,
            code: UNSUPPORTED,
            message: message.to_owned(),
            file: self.file_id,
            range,
            labels: Vec::new(),
            notes: Vec::new(),
            origin: Origin::Translator,
        });
    }
}

fn translate_literal(text: &str, kind: lucid_syntax::SyntaxKind) -> String {
    use lucid_syntax::SyntaxKind as K;
    let clean = text.replace('_', "");
    let (radix, marker, digits) = match kind {
        K::HEX => (
            16,
            'h',
            clean.split_once('h').or_else(|| clean.split_once('H')),
        ),
        K::BIN => (
            2,
            'b',
            clean.split_once('b').or_else(|| clean.split_once('B')),
        ),
        K::DEC => (
            10,
            'd',
            clean.split_once('d').or_else(|| clean.split_once('D')),
        ),
        _ => return text.to_owned(),
    };
    let Some((width, digits)) = digits else {
        return text.to_owned();
    };
    let (width, digits) = if width.is_empty() {
        let width = match marker {
            'h' => digits.len().saturating_mul(4).max(1),
            'b' => digits.len().max(1),
            _ => BigInt::parse_bytes(digits.as_bytes(), radix)
                .map(|value| {
                    let bits = value.bits().max(1);
                    usize::try_from(bits).unwrap_or(32)
                })
                .unwrap_or(32),
        };
        (width.to_string(), digits)
    } else {
        (width.to_owned(), digits)
    };
    format!("{width}'{marker}{digits}")
}

fn symbolic_max(left: &str, right: &str) -> String {
    format!("((({left}) > ({right})) ? ({left}) : ({right}))")
}

fn minimum_unsigned_width(value: &str) -> String {
    format!("(({value}) == 0 ? 1 : $clog2(({value}) + 1))")
}

fn literal_width(text: &str, kind: lucid_syntax::SyntaxKind) -> Option<String> {
    if kind == lucid_syntax::SyntaxKind::INT {
        return BigInt::parse_bytes(text.replace('_', "").as_bytes(), 10)
            .map(|value| value.bits().max(1).to_string());
    }
    translate_literal(text, kind)
        .split_once('\'')
        .map(|(width, _)| width.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use alchitry_diagnostics::FileId;
    use lucid_analysis::{AnalysisDatabase, Project, SourceFile};

    use crate::translate;

    #[test]
    fn translates_parameterized_module_and_round_trips_names() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(4),
            PathBuf::from("src/counter.luc"),
            "module counter #(WIDTH = 8, DEPTH = WIDTH + 1) (input clk, input data[WIDTH], output out[WIDTH]) {\n    sig next[WIDTH] = data\n    always {\n        out = next + DEPTH\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        assert_eq!(translated.files.len(), 1);
        assert!(translated.files[0].text.contains("module M_counter"));
        assert!(translated.files[0].text.contains("_MP_counter_WIDTH"));
        assert!(translated.files[0].text.contains("_MP_counter_DEPTH = "));
        assert!(
            translated.files[0]
                .text
                .contains("$bits(_MP_counter_WIDTH)"),
            "{}",
            translated.files[0].text
        );
        assert!(
            translated.files[0]
                .text
                .contains("_MP_counter_WIDTH + 1'd1")
        );
        assert!(translated.files[0].text.contains("always_comb"));
        assert!(
            translated.files[0]
                .text
                .contains("out = (next + _MP_counter_DEPTH)")
        );
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(12),
                path: PathBuf::from("M_counter.sv"),
                text: translated.files[0].text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
        let names = translated.name_map_json().unwrap();
        assert!(names.contains("M_counter"));
        assert!(names.contains("next"));
        assert_eq!(
            serde_json::from_str::<crate::NameMap>(&names).unwrap(),
            translated.name_map
        );
    }

    #[test]
    fn translates_nested_connection_blocks_and_instance_arrays() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(7),
            PathBuf::from("src/hierarchy.luc"),
            "module child (input clk, input a[4], output out[4]) {\n    always {\n        out = a\n    }\n}\nmodule top #(COUNT = 4) (input clk, input a[4], output out[4]) {\n    .clk(clk) {\n        child connected(.a(a), .out(out))\n        child arrayed[COUNT](.a(a), .out(out))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let top = translated
            .files
            .iter()
            .find(|file| file.name == "M_top.sv")
            .unwrap();
        assert!(top.text.contains(".clk(clk)"));
        assert!(
            top.text.contains("arrayed [0:_MP_top_COUNT-1]"),
            "{}",
            top.text
        );
        let analysis = sv_adapter::analyze(
            &[
                sv_adapter::SvSource {
                    file: FileId(17),
                    path: PathBuf::from("M_child.sv"),
                    text: translated.files[0].text.clone(),
                },
                sv_adapter::SvSource {
                    file: FileId(18),
                    path: PathBuf::from("M_top.sv"),
                    text: top.text.clone(),
                },
            ],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn translates_packed_struct_declarations_members_and_constants() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(8),
            PathBuf::from("src/packet.luc"),
            "module packet (input input_data<Packet>, output result<Packet>) {\n    struct Packet { signed header[8], payload[16], }\n    always {\n        result = <Packet>(.header(input_data.header), .payload(input_data.payload))\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("typedef struct packed"));
        assert!(text.contains("logic signed [8-1:0] header"));
        assert!(text.contains("input T_Packet input_data"), "{text}");
        assert!(text.contains("input_data.header"));
        assert!(text.contains("'{header: input_data.header, payload: input_data.payload}"));
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(28),
                path: PathBuf::from("M_packet.sv"),
                text: text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn emits_shared_global_package_and_qualified_global_constants() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(31),
            PathBuf::from("src/globals.luc"),
            "global Config {\n    const WIDTH = 8\n    enum State { IDLE, RUN }\n}\n".to_owned(),
        );
        let module = SourceFile::new(
            &db,
            FileId(32),
            PathBuf::from("src/app.luc"),
            "module app (input data[Config.WIDTH], output result[Config.WIDTH]) {\n    always {\n        result = data + Config.WIDTH\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, module], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let package = translated
            .files
            .iter()
            .find(|file| file.name == "lucid_globals.sv")
            .unwrap();
        assert!(package.text.contains("package lucid_globals"));
        assert!(package.text.contains("localparam G_Config_WIDTH ="));
        assert!(package.text.contains("G_Config_State_IDLE"));
        let module = translated
            .files
            .iter()
            .find(|file| file.name == "M_app.sv")
            .unwrap();
        assert!(module.text.contains("lucid_globals::G_Config_WIDTH"));
        let sources = translated
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| sv_adapter::SvSource {
                file: FileId(41 + index as u32),
                path: PathBuf::from(&file.name),
                text: file.text.clone(),
            })
            .collect::<Vec<_>>();
        let analysis = sv_adapter::analyze(&sources, &[], &sv_adapter::SvOptions::default());
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn emits_signed_cast_for_reads_but_not_assignment_targets() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(51),
            PathBuf::from("src/signed.luc"),
            "module signed_math (signed input value[8], signed output result[8]) {\n    always {\n        result = value >> 1\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("($signed(value) >> 1'b1)"), "{text}");
        assert!(text.contains("result ="));
        assert!(!text.contains("$signed(result) ="));
    }

    #[test]
    fn lowers_reverse_width_and_resize_builtins() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(61),
            PathBuf::from("src/builtins.luc"),
            "module builtins (input data[8], output reversed[8], output size[32], output resized[4]) {\n    always {\n        reversed = $reverse(data)\n        size = $width(data)\n        resized = $resize(data, 4)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("reversed = {<<{data}}"));
        assert!(text.contains("size = 4'b1000"), "{text}");
        assert!(text.contains("resized = 4'(data)"));
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(62),
                path: PathBuf::from("M_builtins.sv"),
                text: text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }

    #[test]
    fn symbolic_port_width_matches_the_analysis_interface() {
        use std::collections::HashMap;

        use crate::width::WExpr;
        use lucid_analysis::{
            ModuleRef, ParamEnv, module_interface, project_index,
            value::{BitList, Constness, ExprInfo, Value, Width},
        };
        use lucid_syntax::ast;
        use num_bigint::BigInt;

        let db = AnalysisDatabase::default();
        let text = "module sized #(WIDTH = 8) (input data[WIDTH + 1]) {}\n";
        let source = SourceFile::new(
            &db,
            FileId(71),
            PathBuf::from("src/sized.luc"),
            text.to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);
        let module = project_index(&db, project)
            .modules
            .iter()
            .find(|(name, _)| name == "sized")
            .and_then(|(_, module)| match module {
                ModuleRef::Lucid(module) => Some(*module),
                ModuleRef::External(_) => None,
            })
            .unwrap();
        let parsed = lucid_syntax::parse(text);
        let ast_module = parsed
            .tree()
            .items()
            .find_map(|item| match item {
                ast::Item::Module(module) => Some(module),
                _ => None,
            })
            .unwrap();
        let port = ast_module.port_list().unwrap().ports().next().unwrap();
        let dimension = port
            .width()
            .unwrap()
            .array_sizes()
            .last()
            .unwrap()
            .expr()
            .unwrap();
        let symbolic = WExpr::from_expr(&dimension).unwrap();
        let params = HashMap::from([("WIDTH".to_owned(), 8)]);
        assert_eq!(symbolic.eval(&params), Some(9));

        let parameter = ExprInfo {
            value: Value::Bits(BitList::from_bigint(&BigInt::from(8), 4, false)),
            constness: Constness::Constant,
        };
        let environment = ParamEnv::new(&db, vec![("WIDTH".to_owned(), parameter)]);
        let interface = module_interface(&db, project, ModuleRef::Lucid(module), environment);
        assert_eq!(interface.ports[0].width, Width::Bits(9));
    }

    #[test]
    fn translates_dff_clock_sync_async_reset_and_init() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(81),
            PathBuf::from("src/dff.luc"),
            "module dff_test (input clk, input rst, input arst, input data[8], output value[8]) {\n    dff sync[8](.clk(clk), .rst(rst), #INIT(8h03))\n    dff async[8](.clk(clk), .arst(arst))\n    always {\n        sync.d = data\n        async.d = data\n        value = sync.q + async.q\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("always_ff @(posedge clk)"));
        assert!(text.contains("if (rst) D_sync_q <="));
        assert!(text.contains("D_sync_q <= D_sync_d"));
        assert!(text.contains("always_ff @(posedge clk or posedge arst)"));
        assert!(text.contains("D_async_q <= D_async_d"));
        let analysis = sv_adapter::analyze(
            &[sv_adapter::SvSource {
                file: FileId(82),
                path: PathBuf::from("M_dff_test.sv"),
                text: text.clone(),
            }],
            &[],
            &sv_adapter::SvOptions::default(),
        );
        assert!(
            analysis
                .diagnostics
                .iter()
                .all(|diagnostic| diagnostic.severity != alchitry_diagnostics::Severity::Error),
            "{:#?}",
            analysis.diagnostics
        );
    }
}
