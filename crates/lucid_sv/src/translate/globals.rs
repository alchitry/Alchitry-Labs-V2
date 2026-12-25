use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::Diagnostic;
use lucid_analysis::{Db, GlobalId, ModuleTypes, Project, SourceFile, global_scope, parse_file};
use lucid_syntax::ast;

use crate::{SvFile, TranslateOptions};

use super::{
    ModuleState, ProjectContext, Translator, enum_bit_width, expr::constant_literal,
    push_localparam,
};

pub(super) type GlobalTranslation = (
    Option<SvFile>,
    HashMap<String, String>,
    HashMap<String, u32>,
    Vec<Diagnostic>,
);

pub(super) fn translate_globals(
    db: &dyn Db,
    project: Project,
    globals: &[(String, GlobalId<'_>)],
    global_names: &HashSet<String>,
    options: &TranslateOptions,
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
    let module_kinds = HashMap::new();
    let ctx = ProjectContext {
        db,
        project,
        modules: &[],
        module_names: HashMap::new(),
        module_kinds: &module_kinds,
        global_names: global_names.clone(),
        struct_layouts: HashMap::new(),
        global_struct_types: struct_types.clone(),
        global_enum_widths: enum_widths.clone(),
        options: options.clone(),
    };
    let mut state = ModuleState::new(
        entries[0].1.id(db),
        "lucid_globals".to_owned(),
        &empty_types,
    );
    state.struct_types = struct_types.clone();
    state.enum_widths = enum_widths.clone();
    let mut translator = Translator { ctx: &ctx, state };
    let mut output = String::from("package lucid_globals;\n");
    for (namespace, _, global, global_id) in entries {
        let scope = global_scope(db, project, global_id);
        translator.state.current_global = Some(namespace.clone());
        for stat in global.stats() {
            match stat {
                ast::GlobalStat::Const(constant) => {
                    let name = constant.name().map(|name| name.text()).unwrap_or_default();
                    let folded = scope
                        .constants
                        .iter()
                        .find(|(path, _)| {
                            path.len() == 2 && path[0] == namespace && path[1] == name
                        })
                        .map(|(_, info)| info);
                    let value = folded
                        .and_then(|info| constant_literal(&info.value))
                        .or_else(|| constant.value().map(|value| translator.expression(&value)))
                        .unwrap_or_else(|| "'x".to_owned());
                    let ty = folded
                        .and_then(|info| translator.localparam_type(&info.width()))
                        .unwrap_or_default();
                    push_localparam(&mut output, &ty, &format!("G_{namespace}_{name}"), &value);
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
        translator.state.diagnostics,
    )
}
