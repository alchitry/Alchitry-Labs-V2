use std::collections::{BTreeMap, HashMap, HashSet};

use alchitry_diagnostics::{Diagnostic, Origin, Severity};
use lucid_analysis::{
    Db, GlobalId, ModuleRef, ModuleTypes, Project, SourceFile, global_scope, module_types,
    parse_file, project_index,
    value::{Constness, StructType, Value, Width},
};
use lucid_syntax::ast;
use num_bigint::BigInt;
use num_traits::ToPrimitive;
use text_size::TextRange;

use crate::{
    ModuleName, SignalName, SvFile, TranslateOptions, Translation,
    names::{
        dff_name, instance_parameter_name, instance_port_name, legal_name, module_name,
        parameter_name, signal_name,
    },
    width::WExpr,
};

const UNSUPPORTED: &str = "T0001";

type GlobalTranslation = (
    Option<SvFile>,
    HashMap<String, String>,
    HashMap<String, u32>,
    Vec<Diagnostic>,
);

pub fn translate(db: &dyn Db, project: Project) -> Translation {
    translate_with(db, project, &TranslateOptions::default())
}

pub fn translate_with(db: &dyn Db, project: Project, options: &TranslateOptions) -> Translation {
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
    let struct_layouts = index
        .globals
        .first()
        .map(|(_, global)| global_scope(db, project, *global).structs.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|structure| (structure.id, structure))
        .collect::<HashMap<_, _>>();
    let mut result = Translation::default();
    let (global_file, global_struct_types, global_enum_widths, global_diagnostics) =
        translate_globals(
            db,
            project,
            &index.globals,
            &global_names,
            options.simulation,
        );
    if let Some(global_file) = global_file {
        result.files.push(global_file);
    }
    result.diagnostics.extend(global_diagnostics);
    let extern_files = project.extern_files(db);
    for (name, module_ref) in &index.modules {
        let ModuleRef::Lucid(module) = module_ref else {
            continue;
        };
        let source = module.file(db);
        // Header-only stubs describe modules implemented elsewhere (IP cores, Verilog).
        if extern_files.contains(&source) {
            continue;
        }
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
        let param_names: HashSet<String> = ast_module
            .param_list()
            .map(|parameters| {
                parameters
                    .params()
                    .filter_map(|parameter| parameter.name().map(|name| name.text()))
                    .collect()
            })
            .unwrap_or_default();
        let param_map = param_names
            .iter()
            .map(|name| (name.clone(), parameter_name(name)))
            .collect();
        let mut struct_types = global_struct_types.clone();
        let mut enum_widths = global_enum_widths.clone();
        enum_widths.extend(
            ast_module
                .body()
                .map(|body| {
                    body.stats()
                        .filter_map(|stat| match stat {
                            ast::Stat::Enum(enum_dec) => {
                                let name = enum_dec.name()?.text();
                                Some((name, enum_bit_width(enum_dec.variants().count())))
                            }
                            _ => None,
                        })
                        .collect::<HashMap<_, _>>()
                })
                .unwrap_or_default(),
        );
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
        let instance_types = instance_port_types(
            db,
            &ast_module,
            &index.modules,
            &struct_types,
            &global_names,
        );
        let mut translator = ModuleTranslator {
            db,
            project,
            simulation: options.simulation,
            modules: &index.modules,
            file_id,
            sv_module: names
                .get(name)
                .cloned()
                .unwrap_or_else(|| module_name(name)),
            types: facts,
            param_names,
            param_map,
            struct_types,
            struct_layouts: struct_layouts.clone(),
            signal_widths: HashMap::new(),
            enum_widths,
            instance_types,
            current_global: None,
            global_names: global_names.clone(),
            module_names: &names,
            dffs: HashSet::new(),
            instances: HashSet::new(),
            local_enums: HashSet::new(),
            local_names: Vec::new(),
            always_locals: HashMap::new(),
            bound_inouts: HashSet::new(),
            sequential: Vec::new(),
            diagnostics: Vec::new(),
            reverse_functions: BTreeMap::new(),
            symbolic_dimensions: HashMap::new(),
            struct_array_widths: HashMap::new(),
            flattened_signals: HashSet::new(),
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
    use lucid_analysis::SignalKind;
    let mut result = types
        .declarations
        .iter()
        .map(|declaration| SignalName {
            lucid_name: declaration.name.clone(),
            sv_name: match (declaration.kind, declaration.name.split_once('.')) {
                (SignalKind::DffD | SignalKind::DffQ, Some((dff, field))) => dff_name(dff, field),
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
        })
        .collect::<Vec<_>>();
    result.sort_by_key(|signal| (signal.start, signal.end, signal.lucid_name.clone()));
    result.dedup_by(|left, right| left.start == right.start && left.end == right.end);
    result
}

fn instance_port_types<'db>(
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
        let parsed = parse_file(db, child.file(db));
        let Some(child_module) = parsed.tree().items().find_map(|item| match item {
            ast::Item::Module(child_module)
                if child_module
                    .name()
                    .is_some_and(|name| name.text() == module_name) =>
            {
                Some(child_module)
            }
            _ => None,
        }) else {
            continue;
        };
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
            let names = struct_type
                .names()
                .map(|name| name.text())
                .collect::<Vec<_>>();
            let Some(type_name) = names.last() else {
                continue;
            };
            let type_key = if names.len() > 1 && global_names.contains(&names[0]) {
                format!("{}.{}", names[0], type_name)
            } else {
                type_name.clone()
            };
            let sv_type = struct_types
                .get(&type_key)
                .cloned()
                .unwrap_or_else(|| format!("T_{type_key}"));
            result.insert(format!("{instance_name}.{name}"), sv_type);
        }
    }
    result
}

fn translate_globals(
    db: &dyn Db,
    project: Project,
    globals: &[(String, GlobalId<'_>)],
    global_names: &HashSet<String>,
    simulation: bool,
) -> GlobalTranslation {
    let mut entries: Vec<(String, SourceFile, ast::Global, GlobalId<'_>)> = Vec::new();
    let mut struct_types = HashMap::new();
    let mut enum_widths = HashMap::new();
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
            if let ast::GlobalStat::Enum(enum_dec) = &stat
                && let Some(name) = enum_dec.name().map(|name| name.text())
            {
                enum_widths.insert(
                    format!("{namespace}.{name}"),
                    enum_bit_width(enum_dec.variants().count()),
                );
            }
        }
        entries.push((namespace.clone(), source, global, *global_id));
    }
    if entries.is_empty() {
        return (None, struct_types, enum_widths, Vec::new());
    }
    let empty_types = ModuleTypes::default();
    let empty_modules = HashMap::new();
    let mut translator = ModuleTranslator {
        db,
        project,
        simulation,
        modules: &[],
        file_id: entries[0].1.id(db),
        sv_module: "lucid_globals".to_owned(),
        types: &empty_types,
        param_names: HashSet::new(),
        param_map: HashMap::new(),
        struct_types: struct_types.clone(),
        struct_layouts: HashMap::new(),
        signal_widths: HashMap::new(),
        enum_widths: enum_widths.clone(),
        instance_types: HashMap::new(),
        current_global: None,
        global_names: global_names.clone(),
        module_names: &empty_modules,
        dffs: HashSet::new(),
        instances: HashSet::new(),
        local_enums: HashSet::new(),
        local_names: Vec::new(),
        always_locals: HashMap::new(),
        bound_inouts: HashSet::new(),
        sequential: Vec::new(),
        diagnostics: Vec::new(),
        reverse_functions: BTreeMap::new(),
        symbolic_dimensions: HashMap::new(),
        struct_array_widths: HashMap::new(),
        flattened_signals: HashSet::new(),
    };
    let mut output = String::from("package lucid_globals;\n");
    for (namespace, _, global, global_id) in entries {
        let scope = global_scope(db, project, global_id);
        translator.current_global = Some(namespace.clone());
        for stat in global.stats() {
            match stat {
                ast::GlobalStat::Const(constant) => {
                    let name = constant.name().map(|name| name.text()).unwrap_or_default();
                    let folded = scope
                        .constants
                        .iter()
                        .find(|(path, _)| path.last() == Some(&name))
                        .map(|(_, info)| info);
                    let value = folded
                        .and_then(|info| constant_literal(&info.value))
                        .or_else(|| constant.value().map(|value| translator.expression(&value)))
                        .unwrap_or_else(|| "'x".to_owned());
                    let ty = folded
                        .and_then(|info| translator.localparam_type(&info.width()))
                        .unwrap_or_default();
                    output.push_str(&format!(
                        "    localparam {ty}G_{namespace}_{name} = {value};\n"
                    ));
                }
                ast::GlobalStat::Enum(enum_dec) => {
                    let name = enum_dec.name().map(|name| name.text()).unwrap_or_default();
                    let width = enum_bit_width(enum_dec.variants().count());
                    for (index, variant) in enum_dec.variants().enumerate() {
                        output.push_str(&format!(
                            "    localparam logic [{}:0] G_{namespace}_{name}_{} = {width}'d{index};\n",
                            width - 1,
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
        enum_widths,
        translator.diagnostics,
    )
}

#[derive(Clone)]
struct Connection {
    /// `None` is the `.name` shorthand that connects the same-named parent signal.
    expr: Option<ast::Expr>,
    /// Declared in the instance's own connection list rather than an enclosing block.
    local: bool,
}

type Connections = BTreeMap<String, Connection>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SignalMode {
    Read,
    Write,
    /// The plain net name, used for port connections that must not be wrapped.
    Raw,
}

struct ChildPort {
    name: String,
    direction: lucid_analysis::Direction,
    base: String,
    dims: Vec<String>,
    flat_width: Option<String>,
}

struct SequentialDff {
    clock: String,
    reset: Option<String>,
    async_reset: bool,
    q: String,
    d: String,
    init: String,
}

/// Text sections of a module that must appear in declaration-before-use order.
#[derive(Default)]
struct ModuleSections {
    declarations: String,
    instance_declarations: String,
    instances: String,
    assigns: String,
    always: String,
}

struct ModuleTranslator<'a> {
    db: &'a dyn Db,
    project: Project,
    simulation: bool,
    modules: &'a [(String, ModuleRef<'a>)],
    file_id: alchitry_diagnostics::FileId,
    sv_module: String,
    types: &'a ModuleTypes,
    param_names: HashSet<String>,
    /// Lucid parameter name to the SystemVerilog name used in this context.
    param_map: HashMap<String, String>,
    struct_types: HashMap<String, String>,
    struct_layouts: HashMap<u32, StructType>,
    signal_widths: HashMap<String, Width>,
    enum_widths: HashMap<String, u32>,
    instance_types: HashMap<String, String>,
    current_global: Option<String>,
    global_names: HashSet<String>,
    module_names: &'a HashMap<String, String>,
    dffs: HashSet<String>,
    instances: HashSet<String>,
    local_enums: HashSet<String>,
    /// Repeat variables and always-block signals currently in scope.
    local_names: Vec<(String, String)>,
    always_locals: HashMap<u32, String>,
    bound_inouts: HashSet<String>,
    sequential: Vec<SequentialDff>,
    diagnostics: Vec<Diagnostic>,
    reverse_functions: BTreeMap<(String, String), String>,
    symbolic_dimensions: HashMap<String, Vec<String>>,
    struct_array_widths: HashMap<String, String>,
    flattened_signals: HashSet<String>,
}

impl<'a> ModuleTranslator<'a> {
    /// A translator for expressions of a child module, with its parameters renamed.
    fn derived(
        &self,
        types: &'a ModuleTypes,
        lucid_module: &str,
        param_map: HashMap<String, String>,
    ) -> ModuleTranslator<'a> {
        ModuleTranslator {
            db: self.db,
            project: self.project,
            simulation: self.simulation,
            modules: self.modules,
            file_id: self.file_id,
            sv_module: module_name(lucid_module),
            types,
            param_names: param_map.keys().cloned().collect(),
            param_map,
            struct_types: self.struct_types.clone(),
            struct_layouts: self.struct_layouts.clone(),
            signal_widths: HashMap::new(),
            enum_widths: self.enum_widths.clone(),
            instance_types: HashMap::new(),
            current_global: None,
            global_names: self.global_names.clone(),
            module_names: self.module_names,
            dffs: HashSet::new(),
            instances: HashSet::new(),
            local_enums: HashSet::new(),
            local_names: Vec::new(),
            always_locals: HashMap::new(),
            bound_inouts: HashSet::new(),
            sequential: Vec::new(),
            diagnostics: Vec::new(),
            reverse_functions: BTreeMap::new(),
            symbolic_dimensions: HashMap::new(),
            struct_array_widths: HashMap::new(),
            flattened_signals: HashSet::new(),
        }
    }

    fn module(&mut self, module: &ast::Module) -> String {
        let body = module.body();
        self.signal_widths = self
            .types
            .declarations
            .iter()
            .map(|declaration| (declaration.name.clone(), declaration.width.clone()))
            .collect();
        if let Some(body) = &body {
            for node in body.syntax().descendants() {
                if let Some(dff) = ast::DffDec::cast(node.clone())
                    && let Some(name) = dff.name()
                {
                    self.dffs.insert(name.text());
                } else if let Some(instance) = ast::ModuleInst::cast(node.clone())
                    && let Some(name) = instance.name()
                {
                    self.instances.insert(name.text());
                } else if let Some(enum_dec) = ast::EnumDec::cast(node)
                    && let Some(name) = enum_dec.name()
                {
                    self.local_enums.insert(name.text());
                }
            }
        }
        self.collect_symbolic_dimensions(module);
        self.collect_struct_widths(module);
        self.struct_array_widths = self
            .signal_widths
            .iter()
            .filter_map(|(name, width)| {
                self.struct_array_size(name, width)
                    .map(|size| (name.clone(), size))
            })
            .collect();
        self.flattened_signals = self
            .struct_array_widths
            .keys()
            .filter(|name| {
                name.split('.')
                    .next()
                    .is_none_or(|root| !self.instances.contains(root))
            })
            .flat_map(|name| {
                let mut names = vec![name.clone()];
                if let Some(root) = name.strip_suffix(".d").or_else(|| name.strip_suffix(".q")) {
                    names.push(root.to_owned());
                }
                names
            })
            .collect();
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
        // Importing in the header makes global types and constants visible to ports and params.
        if !self.global_names.is_empty() {
            output.push_str(" import lucid_globals::*;");
        }
        let params = module
            .param_list()
            .map(|parameters| parameters.params().collect::<Vec<_>>())
            .unwrap_or_default();
        if !params.is_empty() {
            output.push_str(" #(\n");
            for (index, parameter) in params.iter().enumerate() {
                let name = parameter
                    .name()
                    .map(|name| self.param_sv(&name.text()))
                    .unwrap_or_else(|| "L_missing".to_owned());
                let default = parameter
                    .default()
                    .and_then(|default| default.expr())
                    .map(|expression| self.expression(&expression))
                    .unwrap_or_else(|| "0".to_owned());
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
            let ty = self.declaration_type_named(&name, port.width(), port.is_signed());
            let ty = if direction == "inout" {
                ty.replacen("logic", "wire", 1)
            } else {
                ty
            };
            output.push_str(&format!(
                "    {direction} {ty} {}{}\n",
                signal_name(&[name]),
                if index + 1 == ports.len() { "" } else { "," }
            ));
        }
        output.push_str(");\n");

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
                || self.bound_inouts.contains(&name)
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
            for node in body.syntax().descendants() {
                if let Some(signal) = ast::SigDec::cast(node.clone()) {
                    if let Some(name) = signal.name()
                        && let Some(width) = signal.width()
                    {
                        declarations.push((name.text(), Some(width)));
                    }
                } else if let Some(dff) = ast::DffDec::cast(node)
                    && let Some(name) = dff.name()
                {
                    declarations.push((name.text(), dff.width()));
                }
            }
        }
        for (name, width) in declarations {
            let sizes = width
                .map(|width| width.array_sizes().collect::<Vec<_>>())
                .unwrap_or_default();
            let dimensions = sizes
                .into_iter()
                .filter_map(|dimension| dimension.expr())
                .map(|expression| self.dimension_value(&expression))
                .collect::<Vec<_>>();
            if !dimensions.is_empty() {
                self.symbolic_dimensions.entry(name).or_insert(dimensions);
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
            for node in body.syntax().descendants() {
                if let Some(signal) = ast::SigDec::cast(node.clone()) {
                    if let Some(name) = signal.name()
                        && let Some(width) = signal.width()
                    {
                        declarations.push((name.text(), width, false));
                    }
                } else if let Some(dff) = ast::DffDec::cast(node)
                    && let Some(name) = dff.name()
                    && let Some(width) = dff.width()
                {
                    declarations.push((name.text(), width, true));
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
            let Some(structure) = self.struct_layouts.values().find(|structure| {
                structure.name == qualified_name || structure.name == *short_name
            }) else {
                continue;
            };
            let dimensions = width
                .array_sizes()
                .filter_map(|dimension| dimension.expr())
                .collect::<Vec<_>>();
            let mut shape = Width::Struct(structure.id);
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
            self.signal_widths.insert(name.clone(), shape.clone());
            if dff {
                self.signal_widths
                    .insert(format!("{name}.d"), shape.clone());
                self.signal_widths.insert(format!("{name}.q"), shape);
            }
        }
    }

    fn reverse_functions(&self, output: &mut String) {
        for ((count, element_width), name) in &self.reverse_functions {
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

    fn reverse_shape(&mut self, expression: &ast::Expr, value: &str) -> (String, String) {
        if let Some(info) = self.expression_info(expression) {
            match info.info.width() {
                Width::Bits(width) if width > 0 => return (width.to_string(), "1".to_owned()),
                Width::Array(count, element) => {
                    let element_width = element
                        .bit_count()
                        .map(|width| width.to_string())
                        .unwrap_or_else(|| format!("$bits({value}) / {count}"));
                    return (count.to_string(), element_width);
                }
                Width::UnknownArray(_) => {
                    let signal_dimensions = if let ast::Expr::Signal(signal) = expression {
                        let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
                        if let [name] = names.as_slice() {
                            self.symbolic_dimensions.get(name).cloned()
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some(dimensions) = signal_dimensions {
                        let count = dimensions[0].clone();
                        let element_width = if dimensions.len() == 1 {
                            "1".to_owned()
                        } else {
                            dimensions[1..].join(" * ")
                        };
                        return (count, element_width);
                    }
                }
                Width::Bits(_) | Width::UnknownBits | Width::Unknown | Width::Struct(_) => {}
            }
        }
        if let ast::Expr::Signal(signal) = expression {
            let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
            if let [name] = names.as_slice()
                && let Some(dimensions) = self.symbolic_dimensions.get(name)
            {
                let count = dimensions[0].clone();
                let element_width = if dimensions.len() == 1 {
                    "1".to_owned()
                } else {
                    dimensions[1..].join(" * ")
                };
                return (count, element_width);
            }
        }
        (format!("$bits({value})"), "1".to_owned())
    }

    fn param_sv(&self, name: &str) -> String {
        self.param_map
            .get(name)
            .cloned()
            .unwrap_or_else(|| parameter_name(name))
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
                    let value = self.expression(&initializer);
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
                let ty = constant
                    .value()
                    .and_then(|value| self.expression_info(&value))
                    .map(|info| info.info.width())
                    .and_then(|width| self.localparam_type(&width))
                    .unwrap_or_default();
                sections.declarations.push_str(&format!(
                    "    localparam {ty}{} = {value};\n",
                    signal_name(&[name])
                ));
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
            let ty = self.declaration_type(member.width(), member.is_signed());
            output.push_str(&format!("    {ty} {member_name};\n"));
        }
        output.push_str(&format!("}} {sv_name};\n\n"));
    }

    fn dff(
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
            .map(|connection| self.connection_value(connection, "INIT", true, SignalMode::Read))
            .unwrap_or_else(|| "'0".to_owned());
        sections
            .declarations
            .push_str(&format!("    {ty} {d}, {q} = {init};\n"));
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
        self.sequential.push(SequentialDff {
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
        for dff in &self.sequential {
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

    fn child_module(&self, name: &str) -> Option<ChildModule<'a>> {
        let (_, module_ref) = self.modules.iter().find(|(module, _)| module == name)?;
        match *module_ref {
            ModuleRef::Lucid(module) => {
                let parsed = parse_file(self.db, module.file(self.db));
                let ast_module = parsed.tree().items().find_map(|item| match item {
                    ast::Item::Module(ast_module)
                        if ast_module
                            .name()
                            .is_some_and(|module_name| module_name.text() == name) =>
                    {
                        Some(ast_module)
                    }
                    _ => None,
                })?;
                let types = module_types(self.db, self.project, module);
                Some(ChildModule::Lucid(ast_module, types))
            }
            ModuleRef::External(module) => {
                Some(ChildModule::External(module.interface(self.db).clone()))
            }
        }
    }

    fn instance(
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
        let Some(child) = self.child_module(&module) else {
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

        // Parameter values are evaluated in the parent, as Labs does with `_MP_` localparams.
        let mut rename = HashMap::new();
        let mut overrides = Vec::new();
        let child_params: Vec<(String, String, Option<String>)> = match &child {
            ChildModule::Lucid(child_module, _) => child_module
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
            let value = if let Some(connection) = connection {
                self.connection_value(connection, &name, true, SignalMode::Read)
            } else if let ChildModule::Lucid(child_module, child_types) = &child {
                let default = child_module
                    .param_list()
                    .and_then(|list| {
                        list.params()
                            .find(|param| param.name().is_some_and(|param| param.text() == name))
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
            sections
                .instance_declarations
                .push_str(&format!("    localparam {ty}{local_name} = {value};\n"));
            rename.insert(name.clone(), local_name.clone());
            let per_instance = arrayed && connection.is_some_and(|connection| connection.local);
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

        let child_ports = self.child_ports(&child, &module, &instance_name, &rename, &counts);
        let mut port_connections = Vec::new();
        for port in &child_ports {
            let net = instance_port_name(&instance_name, &port.name);
            let full_dims = if port.flat_width.is_some() {
                port.dims.iter().cloned().collect::<String>()
            } else {
                array_dims
                    .iter()
                    .chain(port.dims.iter())
                    .cloned()
                    .collect::<String>()
            };
            let net_declaration = format!("    {}{} {net};\n", port.base, spaced(&full_dims));
            let value = match ports.get(&port.name) {
                None => {
                    sections.instance_declarations.push_str(&net_declaration);
                    child_net_slice(&net, port, &index_names, &counts, &index_suffix)
                }
                Some(connection) if arrayed && connection.local => match port.direction {
                    lucid_analysis::Direction::InOut => format!(
                        "{}{index_suffix}",
                        self.connection_value(connection, &port.name, false, SignalMode::Raw)
                    ),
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
                        child_net_slice(&net, port, &index_names, &counts, &index_suffix)
                    }
                    lucid_analysis::Direction::Output => {
                        sections.instance_declarations.push_str(&net_declaration);
                        let target =
                            self.connection_value(connection, &port.name, false, SignalMode::Write);
                        sections
                            .assigns
                            .push_str(&format!("    assign {target} = {net};\n"));
                        child_net_slice(&net, port, &index_names, &counts, &index_suffix)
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
                        self.bound_inouts.insert(value.clone());
                    }
                    value
                }
            };
            let port_name = match &child {
                ChildModule::Lucid(..) => signal_name(std::slice::from_ref(&port.name)),
                ChildModule::External(_) => port.name.clone(),
            };
            port_connections.push((port_name, value));
        }

        let indent = "    ".repeat(counts.len() + if arrayed { 2 } else { 1 });
        let mut text = String::new();
        let sv_module = match &child {
            ChildModule::Lucid(..) => self
                .module_names
                .get(&module)
                .cloned()
                .unwrap_or_else(|| module_name(&module)),
            ChildModule::External(_) => module.clone(),
        };
        text.push_str(&format!("{indent}{sv_module}"));
        if !overrides.is_empty() {
            text.push_str(" #(\n");
            for (index, (name, value)) in overrides.iter().enumerate() {
                text.push_str(&format!(
                    "{indent}    .{name}({value}){}\n",
                    if index + 1 == overrides.len() {
                        ""
                    } else {
                        ","
                    }
                ));
            }
            text.push_str(&format!("{indent})"));
        }
        text.push_str(&format!(
            " {} (\n",
            signal_name(std::slice::from_ref(&instance_name))
        ));
        for (index, (name, value)) in port_connections.iter().enumerate() {
            text.push_str(&format!(
                "{indent}    .{name}({value}){}\n",
                if index + 1 == port_connections.len() {
                    ""
                } else {
                    ","
                }
            ));
        }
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
            ChildModule::Lucid(child_module, child_types) => {
                let mut child_translator = self.derived(child_types, module, rename.clone());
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
                            self.signal_widths
                                .insert(instance_port.clone(), parent_width);
                            self.symbolic_dimensions
                                .insert(instance_port.clone(), all_dimensions);
                            let mut total_dimensions = instance_dimensions.to_vec();
                            total_dimensions.push(width.clone());
                            let total_width = product_expression(&total_dimensions);
                            self.struct_array_widths
                                .insert(instance_port.clone(), total_width.clone());
                            self.flattened_signals.insert(instance_port.clone());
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
                            && let Some(struct_type) =
                                self.instance_types.get(&format!("{instance_name}.{name}"))
                        {
                            base = struct_type.clone();
                        }
                        Some(ChildPort {
                            name,
                            direction,
                            base,
                            dims,
                            flat_width,
                        })
                    })
                    .collect()
            }
            ChildModule::External(interface) => interface
                .ports
                .iter()
                .map(|port| {
                    let dims = match &port.sv_dims {
                        Some(dims) => dims
                            .iter()
                            .map(|dimension| packed_dimension(&replace_words(dimension, rename)))
                            .collect(),
                        None => width_dimensions(&port.width).unwrap_or_default(),
                    };
                    ChildPort {
                        name: port.name.clone(),
                        direction: port.direction,
                        base: format!("logic{}", if port.signed { " signed" } else { "" }),
                        dims,
                        flat_width: None,
                    }
                })
                .collect(),
        }
    }

    /// Labs only types localparams whose values are arrays or structs.
    fn localparam_type(&self, width: &Width) -> Option<String> {
        let (Width::Array(..) | Width::Struct(_)) = width else {
            return None;
        };
        width_dimensions(width)?;
        Some(format!("{} ", self.width_type(width, false, false, None)))
    }

    fn width_type(
        &self,
        width: &Width,
        signed: bool,
        net: bool,
        base_type: Option<&str>,
    ) -> String {
        let mut result = if let Some(base_type) = base_type {
            base_type.to_owned()
        } else {
            format!(
                "{}{}",
                if net { "wire" } else { "logic" },
                if signed { " signed" } else { "" }
            )
        };
        if let Some(dims) = width_dimensions(width) {
            result.push_str(&spaced(&dims.concat()));
        }
        result
    }

    fn assign_block(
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

    fn collect_connections(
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

    fn connection_value(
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

    fn dimension_value(&mut self, expression: &ast::Expr) -> String {
        if let Some(info) = self.expression_info(expression)
            && info.info.constness.is_known()
            && let Some(size) = info.info.value.integer()
        {
            return size.to_string();
        }
        if let Some(width) = self.enum_width(expression) {
            return width.to_string();
        }
        WExpr::from_expr(expression)
            .map(|width| width.to_sv_with_context(&self.param_map, self.current_global.as_deref()))
            .unwrap_or_else(|| self.expression(expression))
    }

    fn always_block(&mut self, sections: &mut ModuleSections, always: &ast::AlwaysBlock) {
        for node in always.syntax().descendants() {
            if let Some(signal) = ast::SigDec::cast(node)
                && let Some(name) = signal.name()
            {
                let mut sv_name = format!("L_{}", name.text());
                let mut suffix = 1;
                while self
                    .always_locals
                    .values()
                    .any(|existing| existing == &sv_name)
                {
                    sv_name = format!("L_{}_{suffix}", name.text());
                    suffix += 1;
                }
                let ty =
                    self.declaration_type_named(&name.text(), signal.width(), signal.is_signed());
                sections
                    .declarations
                    .push_str(&format!("    {ty} {sv_name};\n"));
                self.always_locals
                    .insert(u32::from(signal.syntax().text_range().start()), sv_name);
            }
        }
        let mut driven = Vec::new();
        for assign in always
            .syntax()
            .descendants()
            .filter_map(ast::AssignStat::cast)
        {
            let names = assign
                .target()
                .map(|target| target.names().map(|name| name.text()).collect::<Vec<_>>())
                .unwrap_or_default();
            if let [dff, field, ..] = names.as_slice()
                && field == "d"
                && self.dffs.contains(dff)
                && !driven.contains(dff)
            {
                driven.push(dff.clone());
            }
        }
        let scope = self.local_names.len();
        let output = &mut sections.always;
        output.push_str("    always_comb begin\n");
        for dff in &driven {
            output.push_str(&format!(
                "        {} = {};\n",
                dff_name(dff, "d"),
                dff_name(dff, "q")
            ));
        }
        let mut body = String::new();
        if let Some(block) = always.block() {
            self.block(&mut body, &block, 2);
        }
        sections.always.push_str(&body);
        sections.always.push_str("    end\n");
        self.local_names.truncate(scope);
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
                output.push_str(&padding);
                self.if_stat(output, &if_stat, indent);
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
                let Some(name) = signal.name().map(|name| name.text()) else {
                    return;
                };
                let Some(sv_name) = self
                    .always_locals
                    .get(&u32::from(signal.syntax().text_range().start()))
                    .cloned()
                else {
                    return;
                };
                if let Some(initializer) = signal.init() {
                    let value = self.expression(&initializer);
                    output.push_str(&format!("{padding}{sv_name} = {value};\n"));
                }
                self.local_names.push((name, sv_name));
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
            let scope = self.local_names.len();
            self.block(output, &block, indent + 1);
            self.local_names.truncate(scope);
        }
        if let Some(otherwise) = if_stat.else_stat() {
            if let Some(next) = otherwise.if_stat() {
                output.push_str(&format!("{padding}end else "));
                self.if_stat(output, &next, indent);
            } else if let Some(block) = otherwise.block() {
                output.push_str(&format!("{padding}end else begin\n"));
                let scope = self.local_names.len();
                self.block(output, &block, indent + 1);
                self.local_names.truncate(scope);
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
                ast::Expr::Signal(signal) => signal.name().map(|name| name.text()),
                _ => None,
            }
        } else {
            None
        };
        let count = self.expression(&expressions[usize::from(loop_name.is_some())]);
        let start = expressions
            .get(2)
            .map(|value| format!("32'({})", self.expression(value)))
            .unwrap_or_else(|| "32'd0".to_owned());
        let step = expressions
            .get(3)
            .map(|value| format!("32'({})", self.expression(value)))
            .unwrap_or_else(|| "32'd1".to_owned());
        let suffix = format!(
            "{}_{}",
            loop_name.as_deref().unwrap_or("loop"),
            u32::from(repeat.syntax().text_range().start())
        );
        let counter = format!("RC_{suffix}");
        let padding = "    ".repeat(indent);
        // Lucid repeat variables are unsigned 32-bit values, as in Labs.
        output.push_str(&format!("{padding}begin : repeatBlock_{suffix}\n"));
        if let Some(name) = &loop_name {
            let variable = format!("R_{name}");
            output.push_str(&format!(
                "{}logic [31:0] {variable}, {counter};\n",
                "    ".repeat(indent + 1)
            ));
            self.local_names.push((name.clone(), variable));
        } else {
            output.push_str(&format!(
                "{}logic [31:0] {counter};\n",
                "    ".repeat(indent + 1)
            ));
        }
        output.push_str(&format!(
            "{}for ({counter} = 32'd0; {counter} < {count}; {counter} = {counter} + 32'd1) begin\n",
            "    ".repeat(indent + 1)
        ));
        if let Some(name) = &loop_name {
            let variable = format!("R_{name}");
            output.push_str(&format!(
                "{}{} = {start} + ({counter} * {step});\n",
                "    ".repeat(indent + 2),
                variable
            ));
        }
        let scope = self.local_names.len();
        if let Some(block) = repeat.block() {
            self.block(output, &block, indent + 2);
        }
        self.local_names.truncate(scope);
        if loop_name.is_some() {
            self.local_names.pop();
        }
        output.push_str(&format!("{}end\n{padding}end\n", "    ".repeat(indent + 1)));
    }

    fn expression(&mut self, expression: &ast::Expr) -> String {
        let laid_out_struct_constant = matches!(expression, ast::Expr::StructConst(_))
            && self.expression_info(expression).is_some_and(|info| {
                matches!(info.info.value.width(), Width::Struct(id) if self.struct_layouts.contains_key(&id))
            });
        if !laid_out_struct_constant
            && let Some(info) = self.expression_info(expression)
            && matches!(info.info.constness, Constness::Constant | Constness::Known)
            && let Some(literal) = constant_literal(&info.info.value)
        {
            return literal;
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
                // Lucid resizes elements to the merged element width before packing them.
                let element_width =
                    self.expression_info(expression)
                        .and_then(|info| match info.info.width() {
                            Width::Array(_, element) => match *element {
                                Width::Bits(bits) => Some(bits),
                                _ => None,
                            },
                            _ => None,
                        });
                let elements = array
                    .elements()
                    .map(|value| {
                        let translated = self.expression(&value);
                        match element_width {
                            Some(width)
                                if self.expression_info(&value).map(|info| info.info.width())
                                    != Some(Width::Bits(width)) =>
                            {
                                format!("{width}'({translated})")
                            }
                            _ => translated,
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{{{elements}}}")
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
                let values = struct_const
                    .members()
                    .filter_map(|member| Some((member.name()?.text(), member.value()?)))
                    .collect::<HashMap<_, _>>();
                let structure = self.expression_info(expression).and_then(|info| {
                    match info.info.value.width() {
                        Width::Struct(id) => self.struct_layouts.get(&id).cloned(),
                        _ => None,
                    }
                });
                if let Some(structure) = structure {
                    let values = structure
                        .members
                        .iter()
                        .map(|member| {
                            values
                                .get(&member.name)
                                .map(|value| self.expression(value))
                                .unwrap_or_else(|| {
                                    type_bit_count(&member.width, &self.struct_layouts)
                                        .map(|width| format!("{width}'('x)"))
                                        .unwrap_or_else(|| "'x".to_owned())
                                })
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("{{{values}}}")
                } else {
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
            ("$is_sim", []) => if self.simulation { "1'b1" } else { "1'b0" }.to_owned(),
            ("$reverse", [value]) => {
                let argument = call
                    .args()
                    .next()
                    .expect("$reverse has one argument after semantic validation");
                let (count, element_width) = self.reverse_shape(&argument, value);
                let key = (count, element_width);
                let helper = if let Some(helper) = self.reverse_functions.get(&key) {
                    helper.clone()
                } else {
                    let helper = format!("_R_reverse_{}", self.reverse_functions.len());
                    self.reverse_functions.insert(key.clone(), helper.clone());
                    helper
                };
                format!("{helper}({value})")
            }
            ("$resize", [value, width]) => {
                let width = call
                    .args()
                    .nth(1)
                    .and_then(|width| WExpr::from_expr(&width))
                    .map(|width| {
                        width.to_sv_with_context(&self.param_map, self.current_global.as_deref())
                    })
                    .unwrap_or_else(|| width.clone());
                format!("{width}'({value})")
            }
            ("$width", [value]) => call
                .args()
                .next()
                .and_then(|expression| self.enum_width(&expression))
                .map(|width| width.to_string())
                .unwrap_or_else(|| format!("$bits({value})")),
            ("$width", [value, _dimension]) => {
                let expressions = call.args().collect::<Vec<_>>();
                let [base, dimension_expr] = expressions.as_slice() else {
                    return "1'bx".to_owned();
                };
                let dimension = self
                    .expression_info(dimension_expr)
                    .and_then(|info| info.info.value.integer())
                    .and_then(|dimension| dimension.to_usize())
                    .map(|dimension| dimension + 1);
                if let Some(size) =
                    dimension.and_then(|dimension| self.known_dimension_size(base, dimension))
                {
                    size
                } else {
                    let dimension = dimension.map_or_else(
                        || {
                            WExpr::from_expr(dimension_expr)
                                .map(|dimension| {
                                    format!(
                                        "({} + 1)",
                                        dimension.to_sv_with_context(
                                            &self.param_map,
                                            self.current_global.as_deref()
                                        )
                                    )
                                })
                                .unwrap_or_else(|| "1".to_owned())
                        },
                        |dimension| dimension.to_string(),
                    );
                    format!("$size({value}, {dimension})")
                }
            }
            ("$cdiv", [numerator, denominator]) => {
                format!("((({numerator}) + ({denominator}) - 1) / ({denominator}))")
            }
            ("$pow", [base, exponent]) => format!("(({base}) ** ({exponent}))"),
            ("$build" | "$flatten", [value, ..]) => value.clone(),
            ("$fixed_point" | "$c_fixed_point" | "$f_fixed_point", [value, width, fractional]) => {
                let scaled = format!("({value}) * (2 ** ({fractional}))");
                match name.as_str() {
                    // Nearest with ties rounding up, ceiling and floor, as in Labs.
                    "$fixed_point" => format!("({width})'($rtoi($floor({scaled} + 0.5)))"),
                    "$c_fixed_point" => format!("({width})'($rtoi($ceil({scaled})))"),
                    "$f_fixed_point" => format!("({width})'($rtoi($floor({scaled})))"),
                    _ => unreachable!("matched fixed-point function name"),
                }
            }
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
                Width::Unknown | Width::UnknownBits => {}
                _ => return None,
            }
        }
        // Loop variables change every iteration, so they cannot size a SystemVerilog cast.
        if self.references_locals(expression) {
            return None;
        }
        self.symbolic_width(expression)
    }

    fn references_locals(&self, expression: &ast::Expr) -> bool {
        expression
            .syntax()
            .descendants_with_tokens()
            .filter_map(|element| element.into_node())
            .filter_map(ast::Signal::cast)
            .chain(match expression {
                ast::Expr::Signal(signal) => Some(signal.clone()),
                _ => None,
            })
            .filter_map(|signal| signal.name().map(|name| name.text()))
            .any(|name| self.local_names.iter().any(|(local, _)| *local == name))
    }

    fn symbolic_width(&mut self, expression: &ast::Expr) -> Option<String> {
        match expression {
            ast::Expr::Literal(literal) => literal
                .token()
                .and_then(|token| literal_width(token.text(), token.kind())),
            ast::Expr::Signal(signal) => {
                let value = self.signal_with(signal, SignalMode::Raw);
                Some(format!("$bits({value})"))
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
                        let rhs = binary.rhs()?;
                        let info = self.expression_info(&rhs);
                        let amount = info
                            .and_then(|info| info.info.value.integer())
                            .and_then(|value| value.to_u32());
                        let dynamic =
                            info.is_some_and(|info| info.info.constness == Constness::Dynamic);
                        match amount {
                            Some(amount) => format!("({left} + {amount})"),
                            None if !dynamic => {
                                let amount = self.expression(&rhs);
                                format!("({left} + ({amount}))")
                            }
                            None => left,
                        }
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
        self.signal_with(
            signal,
            if read {
                SignalMode::Read
            } else {
                SignalMode::Write
            },
        )
    }

    fn signal_with(&mut self, signal: &ast::Signal, mode: SignalMode) -> String {
        let names = signal
            .names()
            .flat_map(|name| {
                name.text()
                    .split('.')
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        // Names and selections may alternate, as in `points[2].x`.
        let mut head = Vec::new();
        let mut rest = Vec::new();
        for child in signal.syntax().children() {
            if let Some(name) = ast::Name::cast(child.clone()) {
                if rest.is_empty() {
                    head.extend(name.text().split('.').map(str::to_owned));
                } else {
                    rest.extend(name.text().split('.').map(|name| Ok(name.to_owned())));
                }
            } else if let Some(selection) = ast::BitSelection::cast(child) {
                rest.push(Err(selection));
            }
        }
        if let Some(prefix_len) = self.struct_member_prefix_len(&head) {
            let members = head.split_off(prefix_len);
            rest.splice(0..0, members.into_iter().map(Ok));
        }
        let mut value = self.named_signal(&head, mode);
        let mut current_path = head.join(".");
        let mut index = 0;
        while index < rest.len() {
            match &rest[index] {
                Ok(member) => {
                    self.resolve_struct_member_width(&current_path);
                    let selection_count = rest[index + 1..]
                        .iter()
                        .take_while(|segment| segment.is_err())
                        .count();
                    let after = rest[index + 1..index + 1 + selection_count]
                        .iter()
                        .filter_map(|segment| segment.as_ref().err())
                        .collect::<Vec<_>>();
                    if self.flattened_signals.contains(&current_path)
                        && let Some(flattened) = self.packed_struct_member_selection(
                            &value,
                            &current_path,
                            member,
                            &[],
                            &after,
                        )
                    {
                        value = flattened;
                        current_path.push('.');
                        current_path.push_str(member);
                        index += selection_count + 1;
                        continue;
                    }
                    value.push('.');
                    value.push_str(member);
                    current_path.push('.');
                    current_path.push_str(member);
                    index += 1;
                }
                Err(_) => {
                    self.resolve_struct_member_width(&current_path);
                    let selection_count = rest[index..]
                        .iter()
                        .take_while(|segment| segment.is_err())
                        .count();
                    let selections = rest[index..index + selection_count]
                        .iter()
                        .filter_map(|segment| segment.as_ref().err())
                        .collect::<Vec<_>>();
                    let is_flat = self.flattened_signals.contains(&current_path);
                    if is_flat && let Some(Ok(member)) = rest.get(index + selection_count) {
                        let post_start = index + selection_count + 1;
                        let post_count = rest[post_start..]
                            .iter()
                            .take_while(|segment| segment.is_err())
                            .count();
                        let post = rest[post_start..post_start + post_count]
                            .iter()
                            .filter_map(|segment| segment.as_ref().err())
                            .collect::<Vec<_>>();
                        if let Some(flattened) = self.packed_struct_member_selection(
                            &value,
                            &current_path,
                            member,
                            &selections,
                            &post,
                        ) {
                            value = flattened;
                            current_path.push('.');
                            current_path.push_str(member);
                            index += selection_count + 1 + post_count;
                            continue;
                        }
                    }
                    if is_flat
                        && let Some(flattened) =
                            self.packed_array_selection(&value, &selections, &current_path)
                    {
                        value = flattened;
                        index += selection_count;
                        continue;
                    }
                    let base = value.clone();
                    let mut dimension = 1;
                    for selection in &selections {
                        value.push_str(&self.selection_with_dimension(
                            selection,
                            &base,
                            &current_path,
                            dimension,
                        ));
                        dimension += selection.array_indices().count();
                    }
                    index += selection_count;
                }
            }
        }
        if mode == SignalMode::Read && self.signal_signed(signal, &names) {
            value = format!("$signed({value})");
        }
        value
    }

    fn struct_member_prefix_len(&self, names: &[String]) -> Option<usize> {
        for prefix_len in (1..names.len()).rev() {
            let name = names[..prefix_len].join(".");
            let Some(width) = self.signal_widths.get(&name) else {
                continue;
            };
            let mut element = width;
            while let Width::Array(_, next) | Width::UnknownArray(next) = element {
                element = next;
            }
            let Width::Struct(struct_id) = element else {
                continue;
            };
            if self.struct_layouts.get(struct_id).is_some_and(|structure| {
                structure
                    .members
                    .iter()
                    .any(|member| member.name == names[prefix_len])
            }) {
                return Some(prefix_len);
            }
        }
        None
    }

    fn resolve_struct_member_width(&mut self, path: &str) {
        if self.signal_widths.contains_key(path) {
            return;
        }
        let Some((parent, member_name)) = path.rsplit_once('.') else {
            return;
        };
        let parent_is_flat = self.flattened_signals.contains(parent);
        let Some(parent_width) = self.signal_widths.get(parent) else {
            return;
        };
        let mut element = parent_width;
        while let Width::Array(_, next) | Width::UnknownArray(next) = element {
            element = next;
        }
        let Width::Struct(struct_id) = element else {
            return;
        };
        let Some(member) = self.struct_layouts.get(struct_id).and_then(|structure| {
            structure
                .members
                .iter()
                .find(|member| member.name == member_name)
        }) else {
            return;
        };
        self.signal_widths
            .insert(path.to_owned(), member.width.clone());
        if parent_is_flat {
            self.flattened_signals.insert(path.to_owned());
        }
    }

    fn packed_struct_member_selection(
        &mut self,
        base: &str,
        parent_path: &str,
        member_name: &str,
        before: &[&ast::BitSelection],
        after: &[&ast::BitSelection],
    ) -> Option<String> {
        let parent_width = self.signal_widths.get(parent_path)?.clone();
        let parent_dimensions = self.packed_dimensions(parent_path, &parent_width);
        let mut leaf = &parent_width;
        while let Width::Array(_, element) | Width::UnknownArray(element) = leaf {
            leaf = element;
        }
        let Width::Struct(struct_id) = leaf else {
            return None;
        };
        let struct_id = *struct_id;
        let struct_width = type_bit_count(leaf, &self.struct_layouts)?;
        let (parent_offset, parent_selection_width) = if parent_dimensions.is_empty() {
            ("0".to_owned(), struct_width.to_string())
        } else {
            self.packed_array_offset(base, before, parent_path, &parent_width, &parent_dimensions)?
        };
        if parent_selection_width != struct_width.to_string() {
            return None;
        }
        let (member_type, low_width) = {
            let structure = self.struct_layouts.get(&struct_id)?;
            let member_index = structure
                .members
                .iter()
                .position(|member| member.name == member_name)?;
            let member_type = structure.members[member_index].width.clone();
            let low_width =
                structure.members[member_index + 1..]
                    .iter()
                    .try_fold(0u32, |width, member| {
                        type_bit_count(&member.width, &self.struct_layouts)
                            .and_then(|member_width| width.checked_add(member_width))
                    })?;
            (member_type, low_width)
        };
        let member_path = format!("{parent_path}.{member_name}");
        self.signal_widths
            .insert(member_path.clone(), member_type.clone());
        let dimensions = self.packed_dimensions(&member_path, &member_type);
        let member_width = type_bit_count(&member_type, &self.struct_layouts)?;
        let (member_offset, selected_width) = if after.is_empty() {
            ("0".to_owned(), member_width.to_string())
        } else {
            self.packed_array_offset(base, after, &member_path, &member_type, &dimensions)?
        };
        let index = after
            .iter()
            .flat_map(|selection| selection.array_indices())
            .count()
            + 1;
        let offset = [parent_offset, low_width.to_string(), member_offset]
            .into_iter()
            .filter(|offset| offset != "0")
            .collect::<Vec<_>>()
            .join(" + ");
        let offset = if offset.is_empty() {
            "0".to_owned()
        } else {
            offset
        };
        if let Some(selector) = after
            .iter()
            .find_map(|selection| selection.fixed_width_selectors().next())
        {
            let expressions = selector.exprs().collect::<Vec<_>>();
            let [start, width] = expressions.as_slice() else {
                return None;
            };
            let start = self.selection_index(start, base, &member_path, index);
            let width = self.expression(width);
            let direction = selector
                .direction()
                .map(|direction| direction.text().to_owned())
                .unwrap_or_else(|| "+".to_owned());
            return Some(format!(
                "{base}[(({offset}) + ({start})){direction}:({width})]"
            ));
        }
        if let Some(selector) = after
            .iter()
            .find_map(|selection| selection.const_selectors().next())
        {
            let expressions = selector.exprs().collect::<Vec<_>>();
            let [high, low] = expressions.as_slice() else {
                return None;
            };
            let high = self.selection_index(high, base, &member_path, index);
            let low = self.selection_index(low, base, &member_path, index);
            let width = format!("(({high}) - ({low}) + 1)");
            return Some(format!("{base}[(({offset}) + ({low})) +: {width}]"));
        }
        if selected_width == "1" {
            Some(format!("{base}[{offset}]"))
        } else {
            Some(format!("{base}[({offset}) +: ({selected_width})]"))
        }
    }

    fn packed_array_selection(
        &mut self,
        base: &str,
        selections: &[&ast::BitSelection],
        lucid_base: &str,
    ) -> Option<String> {
        let root = lucid_base;
        let width = self.signal_widths.get(root)?.clone();
        let dimensions = self.packed_dimensions(root, &width);
        if dimensions.is_empty() {
            return None;
        }
        let (index, selected_width) =
            self.packed_array_offset(base, selections, lucid_base, &width, &dimensions)?;
        if let Some(selector) = selections
            .iter()
            .find_map(|selection| selection.fixed_width_selectors().next())
        {
            let expressions = selector.exprs().collect::<Vec<_>>();
            let [start, width] = expressions.as_slice() else {
                return None;
            };
            let dimension = selections
                .iter()
                .map(|selection| selection.array_indices().count())
                .sum::<usize>()
                + 1;
            let start = self.selection_index(start, base, lucid_base, dimension);
            let width = self.expression(width);
            let direction = selector
                .direction()
                .map(|direction| direction.text().to_owned())
                .unwrap_or_else(|| "+".to_owned());
            return Some(format!(
                "{base}[(({index}) + ({start})){direction}:({width})]"
            ));
        }
        if let Some(selector) = selections
            .iter()
            .find_map(|selection| selection.const_selectors().next())
        {
            let expressions = selector.exprs().collect::<Vec<_>>();
            let [high, low] = expressions.as_slice() else {
                return None;
            };
            let dimension = selections
                .iter()
                .map(|selection| selection.array_indices().count())
                .sum::<usize>()
                + 1;
            let high = self.selection_index(high, base, lucid_base, dimension);
            let low = self.selection_index(low, base, lucid_base, dimension);
            let width = format!("(({high}) - ({low}) + 1)");
            return Some(format!("{base}[(({index}) + ({low})) +: {width}]"));
        }
        if selected_width == "1" {
            Some(format!("{base}[{index}]"))
        } else {
            Some(format!("{base}[{index} +: ({selected_width})]"))
        }
    }

    fn packed_array_offset(
        &mut self,
        base: &str,
        selections: &[&ast::BitSelection],
        lucid_base: &str,
        width: &Width,
        dimensions: &[String],
    ) -> Option<(String, String)> {
        let indices = selections
            .iter()
            .flat_map(|selection| selection.array_indices())
            .collect::<Vec<_>>();
        let has_bit_selector = selections.iter().any(|selection| {
            selection.const_selectors().next().is_some()
                || selection.fixed_width_selectors().next().is_some()
        });
        if (indices.is_empty() && !has_bit_selector) || indices.len() > dimensions.len() {
            return None;
        }
        let leaf_width = self.packed_leaf_width(width, dimensions.len())?;
        let mut terms = Vec::with_capacity(indices.len());
        for (index, expression) in indices.iter().enumerate() {
            let expression = expression.expr()?;
            let index_value = self.selection_index(&expression, base, lucid_base, index + 1);
            let stride = product_width(&dimensions[index + 1..], leaf_width);
            terms.push(format!("({index_value}) * ({stride})"));
        }
        let offset = if terms.is_empty() {
            "0".to_owned()
        } else {
            terms.join(" + ")
        };
        let selected_width = product_width(&dimensions[indices.len()..], leaf_width);
        Some((offset, selected_width))
    }

    fn packed_dimensions(&self, name: &str, width: &Width) -> Vec<String> {
        let root = name
            .strip_suffix(".d")
            .or_else(|| name.strip_suffix(".q"))
            .unwrap_or(name);
        self.symbolic_dimensions
            .get(root)
            .cloned()
            .unwrap_or_else(|| {
                let mut dimensions = Vec::new();
                let mut current = width;
                loop {
                    match current {
                        Width::Array(length, element) => {
                            dimensions.push(length.to_string());
                            current = element;
                        }
                        Width::UnknownArray(_) | Width::UnknownBits | Width::Unknown => break,
                        Width::Bits(bits) if *bits > 1 => {
                            dimensions.push(bits.to_string());
                            break;
                        }
                        Width::Bits(_) | Width::Struct(_) => break,
                    }
                }
                dimensions
            })
    }

    fn packed_leaf_width(&self, width: &Width, dimensions: usize) -> Option<u32> {
        let mut current = width;
        for _ in 0..dimensions {
            current = match current {
                Width::Array(_, element) | Width::UnknownArray(element) => element,
                Width::Bits(_) | Width::UnknownBits | Width::Unknown => return Some(1),
                Width::Struct(_) => return None,
            };
        }
        type_bit_count(current, &self.struct_layouts)
            .or_else(|| matches!(current, Width::UnknownBits | Width::Unknown).then_some(1))
    }

    /// Uses the checker's signedness so translated reads agree with Lucid evaluation.
    fn signal_signed(&self, signal: &ast::Signal, names: &[String]) -> bool {
        let range = signal.syntax().text_range();
        if let Some(info) = self.types.expressions.iter().find(|info| {
            info.start == u32::from(range.start()) && info.end == u32::from(range.end())
        }) && let Value::Bits(bits) = &info.info.value
        {
            return bits.signed;
        }
        signal.bit_selection().is_none()
            && self
                .types
                .declarations
                .iter()
                .any(|declaration| declaration.name == names.join(".") && declaration.signed)
    }

    fn named_signal(&self, names: &[String], mode: SignalMode) -> String {
        let with_members = |base: String, members: &[String]| {
            if members.is_empty() {
                base
            } else {
                format!("{base}.{}", members.join("."))
            }
        };
        let [first, rest @ ..] = names else {
            return "L_missing".to_owned();
        };
        if let Some((_, local)) = self
            .local_names
            .iter()
            .rev()
            .find(|(name, _)| name == first)
        {
            return with_members(local.clone(), rest);
        }
        if mode == SignalMode::Write
            && rest.is_empty()
            && self.types.declarations.iter().any(|declaration| {
                declaration.name == *first && declaration.kind == lucid_analysis::SignalKind::InOut
            })
        {
            return format!("IO_{first}");
        }
        if !rest.is_empty() && self.global_names.contains(first) {
            return format!("lucid_globals::G_{first}_{}", rest.join("_"));
        }
        if rest.is_empty()
            && let Some(namespace) = &self.current_global
        {
            return format!("G_{namespace}_{first}");
        }
        match rest {
            [member] if self.local_enums.contains(first) => {
                return enum_member_name(first, member);
            }
            [field, members @ ..]
                if self.dffs.contains(first) && matches!(field.as_str(), "d" | "q") =>
            {
                return with_members(dff_name(first, field), members);
            }
            members if self.dffs.contains(first) && !members.is_empty() => {
                let field = if mode == SignalMode::Write { "d" } else { "q" };
                return with_members(dff_name(first, field), members);
            }
            [port, members @ ..] if self.instances.contains(first) => {
                return with_members(instance_port_name(first, port), members);
            }
            [] if self.param_names.contains(first) || self.param_map.contains_key(first) => {
                return self.param_sv(first);
            }
            _ => {}
        }
        signal_name(names)
    }

    fn enum_width(&self, expression: &ast::Expr) -> Option<u32> {
        let ast::Expr::Signal(signal) = expression else {
            return None;
        };
        let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
        let name = match names.as_slice() {
            [name] => name.clone(),
            [namespace, name] if self.global_names.contains(namespace) => {
                format!("{namespace}.{name}")
            }
            _ => return None,
        };
        self.enum_widths.get(&name).copied()
    }

    fn selection_with_dimension(
        &mut self,
        selection: &ast::BitSelection,
        base: &str,
        lucid_base: &str,
        mut dimension: usize,
    ) -> String {
        let mut result = String::new();
        for child in selection.syntax().children() {
            if let Some(index) = ast::ArrayIndex::cast(child.clone()) {
                if let Some(expression) = index.expr() {
                    let value = self.selection_index(&expression, base, lucid_base, dimension);
                    result.push_str(&format!("[{value}]"));
                }
                dimension += 1;
            } else if let Some(selector) = ast::BitSelectorConst::cast(child.clone()) {
                let expressions = selector.exprs().collect::<Vec<_>>();
                if let [high, low] = expressions.as_slice() {
                    let high = self.selection_index(high, base, lucid_base, dimension);
                    let low = self.selection_index(low, base, lucid_base, dimension);
                    result.push_str(&format!("[{high}:{low}]"));
                }
            } else if let Some(selector) = ast::BitSelectorFixWidth::cast(child) {
                let expressions = selector.exprs().collect::<Vec<_>>();
                if let [start, width] = expressions.as_slice() {
                    let start = self.selection_index(start, base, lucid_base, dimension);
                    let direction = selector
                        .direction()
                        .map(|direction| direction.text().to_string())
                        .unwrap_or_else(|| "+".to_owned());
                    let width = self.expression(width);
                    result.push_str(&format!("[{start}{direction}:{width}]"));
                }
            }
        }
        result
    }

    /// Lucid counts negative signed indices from the end, like Labs' `absString`.
    fn selection_index(
        &mut self,
        expression: &ast::Expr,
        base: &str,
        lucid_base: &str,
        dimension: usize,
    ) -> String {
        let signed = self.expression_signed(expression);
        let size = self.known_dimension_size_for_name(lucid_base, dimension);
        if signed
            && let Some(info) = self.expression_info(expression)
            && info.info.constness.is_known()
            && let Some(value) = info.info.value.integer()
        {
            return if value < BigInt::from(0) {
                let offset = -value;
                match size {
                    Some(size) => format!("(({size}) - {offset})"),
                    None => format!("($size({base}, {dimension}) - {offset})"),
                }
            } else {
                value.to_string()
            };
        }
        let value = self.expression(expression);
        if signed {
            size.map_or_else(
                || format!("(({value}) < 0 ? $size({base}, {dimension}) + ({value}) : ({value}))"),
                |size| format!("(({value}) < 0 ? ({size}) + ({value}) : ({value}))"),
            )
        } else {
            value
        }
    }

    fn known_dimension_size_for_name(&self, name: &str, dimension: usize) -> Option<String> {
        let declaration_name = name
            .strip_suffix(".q")
            .or_else(|| name.strip_suffix(".d"))
            .unwrap_or(name);
        self.symbolic_dimensions
            .get(declaration_name)
            .and_then(|dimensions| dimensions.get(dimension.checked_sub(1)?))
            .cloned()
    }

    fn known_dimension_size(&self, expression: &ast::Expr, dimension: usize) -> Option<String> {
        if let ast::Expr::Signal(signal) = expression
            && signal.bit_selection().is_none()
        {
            let names = signal.names().map(|name| name.text()).collect::<Vec<_>>();
            if let Some(size) = self.known_dimension_size_for_name(&names.join("."), dimension) {
                return Some(size);
            }
        }
        let width = self.expression_info(expression)?.info.value.width();
        width_dimension_size(&width, dimension).map(|size| size.to_string())
    }

    fn declaration_type(&mut self, width: Option<ast::SignalWidth>, signed: bool) -> String {
        let (base, dims) = self.declaration_parts(width, signed);
        format!("{base}{}", spaced(&dims.concat()))
    }

    fn declaration_type_named(
        &mut self,
        name: &str,
        width: Option<ast::SignalWidth>,
        signed: bool,
    ) -> String {
        let declaration_name = name
            .strip_suffix(".d")
            .or_else(|| name.strip_suffix(".q"))
            .unwrap_or(name);
        if let Some(width) = self
            .struct_array_widths
            .get(name)
            .or_else(|| self.struct_array_widths.get(declaration_name))
            .or_else(|| self.struct_array_widths.get(&format!("{name}.d")))
            .or_else(|| self.struct_array_widths.get(&format!("{name}.q")))
            .cloned()
        {
            format!("logic [({width})-1:0]")
        } else if let Some((_, width, _)) =
            self.struct_array_info_for_ast(name, width.clone(), false)
        {
            format!("logic [({width})-1:0]")
        } else {
            self.declaration_type(width, signed)
        }
    }

    fn struct_array_info_for_ast(
        &mut self,
        name: &str,
        syntax_width: Option<ast::SignalWidth>,
        allow_scalar: bool,
    ) -> Option<(Width, String, Vec<String>)> {
        let typed_width = self
            .types
            .declarations
            .iter()
            .find(|declaration| declaration.name == name)
            .map(|declaration| declaration.width.clone())?;
        let dimensions = syntax_width?
            .array_sizes()
            .filter_map(|dimension| dimension.expr())
            .map(|expression| self.dimension_value(&expression))
            .collect::<Vec<_>>();
        let mut element = &typed_width;
        while let Width::Array(_, next) | Width::UnknownArray(next) = element {
            element = next;
        }
        let is_struct = matches!(element, Width::Struct(_));
        if dimensions.is_empty() && !is_struct && !allow_scalar {
            return None;
        }
        let leaf_width = if is_struct {
            type_bit_count(element, &self.struct_layouts)?
        } else {
            self.packed_leaf_width(&typed_width, dimensions.len())?
        };
        let total_width = type_bit_count(&typed_width, &self.struct_layouts)
            .map(|width| width.to_string())
            .unwrap_or_else(|| product_width(&dimensions, leaf_width));
        Some((typed_width, total_width, dimensions))
    }

    fn struct_array_size(&self, name: &str, width: &Width) -> Option<String> {
        let dimensions = self.packed_dimensions(name, width);
        let mut element = width;
        while let Width::Array(_, next) | Width::UnknownArray(next) = element {
            element = next;
        }
        let is_struct = matches!(element, Width::Struct(_));
        if dimensions.is_empty() && !is_struct {
            return None;
        }
        if dimensions.len() <= 1 && !is_struct {
            return None;
        }
        let leaf_width = if is_struct {
            type_bit_count(element, &self.struct_layouts)?
        } else {
            self.packed_leaf_width(width, dimensions.len())?
        };
        type_bit_count(width, &self.struct_layouts)
            .map(|width| width.to_string())
            .or_else(|| Some(product_width(&dimensions, leaf_width)))
    }

    /// The element type and packed dimensions (outermost first) of a declaration.
    fn declaration_parts(
        &mut self,
        width: Option<ast::SignalWidth>,
        signed: bool,
    ) -> (String, Vec<String>) {
        let logic = format!("logic{}", if signed { " signed" } else { "" });
        let Some(width) = width else {
            return (logic, Vec::new());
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
            .unwrap_or(logic);
        let dims = width
            .array_sizes()
            .filter_map(|dimension| dimension.expr())
            .map(|expression| packed_dimension(&self.dimension_value(&expression)))
            .collect();
        (base_type, dims)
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

fn width_dimension_size(width: &Width, dimension: usize) -> Option<u32> {
    if dimension == 0 {
        return None;
    }
    match (width, dimension) {
        (Width::Bits(bits), 1) => Some(*bits),
        (Width::Array(length, _), 1) => Some(*length),
        (Width::Array(_, element), dimension) => width_dimension_size(element, dimension - 1),
        _ => None,
    }
}

fn type_bit_count(width: &Width, structs: &HashMap<u32, StructType>) -> Option<u32> {
    fn count(
        width: &Width,
        structs: &HashMap<u32, StructType>,
        visiting: &mut HashSet<u32>,
    ) -> Option<u32> {
        match width {
            Width::Bits(bits) => Some(*bits),
            Width::Array(length, element) => {
                count(element, structs, visiting)?.checked_mul(*length)
            }
            Width::Struct(id) => {
                if !visiting.insert(*id) {
                    return None;
                }
                let structure = structs.get(id)?;
                let bits = structure.members.iter().try_fold(0u32, |total, member| {
                    total.checked_add(count(&member.width, structs, visiting)?)
                });
                visiting.remove(id);
                bits
            }
            Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
        }
    }

    count(width, structs, &mut HashSet::new())
}

fn product_width(dimensions: &[String], leaf_width: u32) -> String {
    let mut factors = dimensions.to_vec();
    if leaf_width != 1 || factors.is_empty() {
        factors.push(leaf_width.to_string());
    }
    factors.join(" * ")
}

enum ChildModule<'a> {
    Lucid(ast::Module, &'a ModuleTypes),
    External(lucid_analysis::ModuleInterface),
}

/// A packed `[msb:0]` range for a dimension size, folding numeric sizes as Labs does.
fn packed_dimension(size: &str) -> String {
    match size.trim().parse::<u64>() {
        Ok(size) if size > 0 => format!("[{}:0]", size - 1),
        _ => format!("[({size})-1:0]"),
    }
}

fn product_expression(factors: &[String]) -> String {
    factors.join(" * ")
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

fn spaced(dims: &str) -> String {
    if dims.is_empty() {
        String::new()
    } else {
        format!(" {dims}")
    }
}

/// Every Lucid dimension is packed, outermost first, matching Labs' `verilogArrayWidths`.
fn width_dimensions(width: &Width) -> Option<Vec<String>> {
    match width {
        Width::Bits(1) | Width::Struct(_) => Some(Vec::new()),
        Width::Bits(bits) => Some(vec![packed_dimension(&bits.to_string())]),
        Width::Array(size, element) => {
            let mut dims = vec![packed_dimension(&size.to_string())];
            dims.extend(width_dimensions(element)?);
            Some(dims)
        }
        Width::UnknownBits | Width::UnknownArray(_) | Width::Unknown => None,
    }
}

/// Folds constant bits and arrays; arrays list their highest index first, as Labs does.
fn constant_literal(value: &Value) -> Option<String> {
    match value {
        Value::Bits(_) => value_literal(value),
        Value::Array(values) => Some(format!(
            "{{{}}}",
            values
                .iter()
                .rev()
                .map(constant_literal)
                .collect::<Option<Vec<_>>>()?
                .join(", ")
        )),
        _ => None,
    }
}

fn value_literal(value: &Value) -> Option<String> {
    let Value::Bits(bits) = value else {
        return None;
    };
    let digits = bits
        .bits
        .iter()
        .rev()
        .map(|bit| bit.as_char())
        .collect::<String>();
    Some(format!(
        "{}'{}b{digits}",
        bits.width(),
        if bits.signed { "s" } else { "" }
    ))
}

/// Replaces whole identifiers, used for parameter names inside SystemVerilog width text.
fn replace_words(text: &str, replacements: &HashMap<String, String>) -> String {
    let mut output = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, output: &mut String| {
        if !word.is_empty() {
            output.push_str(replacements.get(word.as_str()).unwrap_or(word));
            word.clear();
        }
    };
    for character in text.chars() {
        if character.is_ascii_alphanumeric() || character == '_' || character == '$' {
            word.push(character);
        } else {
            flush(&mut word, &mut output);
            output.push(character);
        }
    }
    flush(&mut word, &mut output);
    output
}

fn enum_member_name(enum_name: &str, member: &str) -> String {
    legal_name(format!("E_{enum_name}_{member}"))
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

fn enum_bit_width(variants: usize) -> u32 {
    variants.max(2).next_power_of_two().trailing_zeros()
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

    use crate::{TranslateOptions, translate, translate_with};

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
        assert!(translated.files[0].text.contains("module counter #("));
        assert!(translated.files[0].text.contains("parameter WIDTH = "));
        assert!(translated.files[0].text.contains("parameter DEPTH = "));
        assert!(
            translated.files[0].text.contains("$bits(WIDTH)"),
            "{}",
            translated.files[0].text
        );
        assert!(translated.files[0].text.contains("WIDTH + 1'd1"));
        assert!(translated.files[0].text.contains("always_comb"));
        assert!(translated.files[0].text.contains("(next + DEPTH)"));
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
        assert!(names.contains("\"sv_module\": \"counter\""));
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
            "module child (input clk, input a[4], output out[4]) {\n    always {\n        out = a\n    }\n}\nmodule top #(COUNT = 4) (input clk, input a[4], output out[4], input many[COUNT][4], output outs[COUNT][4]) {\n    .clk(clk) {\n        child connected(.a(a), .out(out))\n        child arrayed[COUNT](.a(many), .out(outs))\n    }\n}\n".to_owned(),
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
            .find(|file| file.name == "top.sv")
            .unwrap();
        for expected in [
            ".clk(clk)",
            ".a(a)",
            ".out(out)",
            "genvar idx_0_arrayed;",
            "for (idx_0_arrayed = 0; idx_0_arrayed < COUNT; idx_0_arrayed = idx_0_arrayed + 1)",
            "logic [(COUNT * 4)-1:0] M_arrayed_a;",
            "assign M_arrayed_a = many;",
            ".a(M_arrayed_a[(idx_0_arrayed) * (4) +: (4)])",
            "assign outs = M_arrayed_out;",
            ".out(M_arrayed_out[(idx_0_arrayed) * (4) +: (4)])",
        ] {
            assert!(
                top.text.contains(expected),
                "missing {expected}:\n{}",
                top.text
            );
        }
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
        assert!(text.contains("logic signed [7:0] header"));
        assert!(text.contains("input T_Packet input_data"), "{text}");
        assert!(text.contains("input_data.header"));
        assert!(
            text.contains("'{header: input_data.header, payload: input_data.payload}"),
            "{text}"
        );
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
            .find(|file| file.name == "app.sv")
            .unwrap();
        // Constant global values fold to sized literals, as Labs does for constant expressions.
        assert!(
            module.text.contains("input logic [(8)-1:0] data"),
            "{}",
            module.text
        );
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
        assert!(text.contains("reversed = _R_reverse_0(data)"), "{text}");
        assert!(text.contains("for (i = 0; i < (8); i = i + 1)"), "{text}");
        assert!(!text.contains("{<<"), "{text}");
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
    fn translation_options_control_is_sim() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(63),
            PathBuf::from("src/simulation.luc"),
            "module simulation (output sim) {\n    always {\n        sim = $is_sim()\n    }\n}\n"
                .to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let build = translate(&db, project);
        let simulation = translate_with(&db, project, &TranslateOptions { simulation: true });

        assert!(build.files[0].text.contains("sim = 1'b0"));
        assert!(simulation.files[0].text.contains("sim = 1'b1"));
    }

    #[test]
    fn reverse_uses_packed_array_shape_and_symbolic_dimensions() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(64),
            PathBuf::from("src/reverse_array.luc"),
            "module reverse_array #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], output reversed[COUNT][WIDTH]) {\n    always {\n        reversed = $reverse(data)\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("reversed = _R_reverse_0(data)"), "{text}");
        assert!(text.contains("(COUNT) * (WIDTH)"), "{text}");
        assert!(text.contains("i < (COUNT)"), "{text}");
        assert!(!text.contains("{<<"), "{text}");
    }

    #[test]
    fn known_array_dimensions_are_used_for_widths_and_negative_selections() {
        let db = AnalysisDatabase::default();
        let source = SourceFile::new(
            &db,
            FileId(65),
            PathBuf::from("src/dimensions.luc"),
            "module dimensions #(COUNT = 3, WIDTH = 8) (input data[COUNT][WIDTH], signed input index[4], output size[4], output selected[WIDTH]) {\n    always {\n        size = $width(data, 0)\n        selected = data[index]\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = &translated.files[0].text;
        assert!(text.contains("size = $unsigned("), "{text}");
        assert!(text.contains("(COUNT) + ($signed(index))"), "{text}");
        assert!(!text.contains("$size(data"), "{text}");
    }

    #[test]
    fn packed_struct_member_after_dynamic_array_index_is_flattened() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(66),
            PathBuf::from("src/structs.luc"),
            "global Bus {\n    struct word {\n        high[4],\n        low[2]\n    }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(67),
            PathBuf::from("src/struct_array.luc"),
            "module struct_array #(COUNT = 3) (input data[COUNT]<Bus.word>, signed input index[4], output value[4]) {\n    always {\n        value = data[index].high\n    }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = translated
            .files
            .iter()
            .find(|file| file.name == "struct_array.sv")
            .unwrap()
            .text
            .as_str();
        assert!(text.contains("$signed(index)"), "{text}");
        assert!(text.contains("(6) + 2) +: (4)]"), "{text}");
        assert!(text.contains("logic [(COUNT * 6)-1:0] data"), "{text}");
    }

    #[test]
    fn scalar_struct_ports_are_flattened_and_member_accesses_use_bit_offsets() {
        let db = AnalysisDatabase::default();
        let global = SourceFile::new(
            &db,
            FileId(68),
            PathBuf::from("src/scalar_struct.luc"),
            "global Bus {\n    struct word {\n        high[4],\n        low[2]\n    }\n}\n"
                .to_owned(),
        );
        let source = SourceFile::new(
            &db,
            FileId(69),
            PathBuf::from("src/scalar_struct_top.luc"),
            "module scalar_struct_top (input data<Bus.word>, output high[4]) {\n    always { high = data.high }\n}\n".to_owned(),
        );
        let project = Project::new(&db, vec![global, source], Vec::new(), Vec::new(), None);

        let translated = translate(&db, project);

        assert!(
            translated.diagnostics.is_empty(),
            "{:#?}",
            translated.diagnostics
        );
        let text = translated
            .files
            .iter()
            .find(|file| file.name == "scalar_struct_top.sv")
            .unwrap()
            .text
            .as_str();
        assert!(text.contains("logic [(6)-1:0] data"), "{text}");
        assert!(text.contains("high = data[(2) +: (4)]"), "{text}");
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
        assert!(
            text.contains("logic [7:0] D_sync_d, D_sync_q = 8'b00000011;"),
            "{text}"
        );
        assert!(text.contains("D_sync_d = D_sync_q;"));
        assert!(text.contains("if (rst) begin\n            D_sync_q <= 8'b00000011;"));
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
