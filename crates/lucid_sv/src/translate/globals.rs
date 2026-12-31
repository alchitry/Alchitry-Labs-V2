use std::collections::{HashMap, HashSet};

use alchitry_diagnostics::Diagnostic;
use lucid_analysis::{
    Db, GlobalId, ModuleTypes, Project, SourceFile, global_scope_with_sim, parse_file,
};
use lucid_syntax::ast;

use crate::{SvFile, TranslateOptions};

use super::{
    ModuleState, ProjectContext, Translator, enum_bit_width, expr::LiteralRadix, push_localparam,
};

pub(super) struct GlobalTranslation {
    pub(super) file: Option<SvFile>,
    pub(super) struct_types: HashMap<String, String>,
    pub(super) enum_widths: HashMap<String, u32>,
    pub(super) const_radices: HashMap<String, LiteralRadix>,
    pub(super) diagnostics: Vec<Diagnostic>,
}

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
        return GlobalTranslation {
            file: None,
            struct_types,
            enum_widths,
            const_radices: HashMap::new(),
            diagnostics: Vec::new(),
        };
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
        global_const_radices: HashMap::new(),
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

    let global_consts: Vec<_> = entries
        .iter()
        .flat_map(|(namespace, _, global, _)| {
            global.stats().filter_map(move |stat| match stat {
                ast::GlobalStat::Const(constant) => Some((
                    namespace.clone(),
                    constant.name()?.text(),
                    constant.value()?,
                )),
                _ => None,
            })
        })
        .collect();
    loop {
        let mut changed = false;
        for (namespace, name, value) in &global_consts {
            let qualified = format!("{namespace}.{name}");
            if !translator.state.const_radices.contains_key(&qualified) {
                translator.state.current_global = Some(namespace.clone());
                if let Some(radix) = translator.expression_radix(value) {
                    translator.state.const_radices.insert(qualified, radix);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    let const_radices = translator.state.const_radices.clone();

    let mut output = String::from("package lucid_globals;\n");
    for (namespace, _, global, global_id) in entries {
        let scope = global_scope_with_sim(db, project, global_id, options.simulation);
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
                    let expr = constant.value();
                    let value = folded
                        .and_then(|info| {
                            translator.constant_literal_for_expr(&info.value, expr.as_ref())
                        })
                        .or_else(|| expr.map(|value| translator.expression(&value)))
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
    GlobalTranslation {
        file: Some(SvFile {
            name: "lucid_globals.sv".to_owned(),
            text: output,
        }),
        struct_types,
        enum_widths,
        const_radices,
        diagnostics: translator.state.diagnostics,
    }
}
