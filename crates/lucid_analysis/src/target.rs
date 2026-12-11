use std::collections::HashMap;

use lucid_syntax::ast;

use crate::{
    Db, GlobalScope, ModuleInterface, ModuleRef, ParamEnv, Project, Scope,
    eval::{EvalDiagnostic, evaluate},
    global::global_scope,
    index::project_index,
    signature::{ParamSignature, module_interface, module_signature},
    value::{Constness, ExprInfo, StructType, Value},
};

pub fn target_interface(
    db: &dyn Db,
    project: Project,
    module_name: &str,
    overrides: &[(String, Value)],
) -> Result<(ModuleInterface, Vec<StructType>), Vec<String>> {
    let index = project_index(db, project);
    let Some((_, module)) = index.modules.iter().find(|(name, _)| name == module_name) else {
        return Err(vec![format!(
            "Unknown simulation target module '{module_name}'"
        )]);
    };

    let mut errors = Vec::new();
    let mut override_map = HashMap::new();
    for (name, value) in overrides {
        if value.integer().is_none() {
            errors.push(format!("Parameter '{name}' must be an integer"));
        }
        if override_map.insert(name.clone(), value.clone()).is_some() {
            errors.push(format!("Parameter '{name}' was specified more than once"));
        }
    }

    let (parameters, constraint_exprs, defaults, globals) = match module {
        ModuleRef::Lucid(module_id) => {
            let signature = module_signature(db, project, *module_id);
            let globals = project_globals(db, project, &index.globals);
            let parsed = crate::parse_file(db, module_id.file(db));
            let ast_module = parsed
                .tree()
                .items()
                .into_iter()
                .find_map(|item| match item {
                    ast::Item::Module(module)
                        if module
                            .name()
                            .is_some_and(|name| name.text() == *module_id.name(db)) =>
                    {
                        Some(module)
                    }
                    _ => None,
                });
            let mut constraint_exprs = HashMap::new();
            let mut defaults = HashMap::new();
            if let Some(param_list) = ast_module.and_then(|module| module.param_list()) {
                for parameter in param_list.params() {
                    let Some(name) = parameter.name().map(|name| name.text()) else {
                        continue;
                    };
                    if let Some(expression) = parameter
                        .constraint()
                        .and_then(|constraint| constraint.expr())
                    {
                        constraint_exprs.insert(name.clone(), expression);
                    }
                    if let Some(expression) = parameter.default().and_then(|default| default.expr())
                    {
                        defaults.insert(name, expression);
                    }
                }
            }
            (
                signature.params.clone(),
                constraint_exprs,
                defaults,
                globals,
            )
        }
        ModuleRef::External(external) => {
            let interface = external.interface(db);
            let parameters = interface
                .params
                .iter()
                .map(|parameter| ParamSignature {
                    name: parameter.name.clone(),
                    default: parameter
                        .default
                        .clone()
                        .map(|value| ExprInfo::new(value, Constness::Constant)),
                    test_only: false,
                    has_constraint: false,
                    constraint: None,
                })
                .collect();
            (
                parameters,
                HashMap::new(),
                HashMap::new(),
                project_globals(db, project, &index.globals),
            )
        }
    };

    for name in override_map.keys() {
        if !parameters.iter().any(|parameter| parameter.name == *name) {
            errors.push(format!(
                "Unknown parameter '{name}' on simulation target '{module_name}'"
            ));
        }
    }

    let mut values = Vec::with_capacity(parameters.len());
    let mut scope = Scope::new(globals.clone());
    for parameter in &parameters {
        let value = if let Some(value) = override_map.get(&parameter.name) {
            Some(ExprInfo::new(value.clone(), Constness::Constant))
        } else if let Some(expression) = defaults.get(&parameter.name) {
            let mut diagnostics = Vec::<EvalDiagnostic>::new();
            let evaluated = evaluate(expression, &scope, &mut diagnostics);
            if evaluated.is_poisoned()
                || diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.severity == alchitry_diagnostics::Severity::Error)
            {
                errors.push(format!(
                    "Unable to evaluate default for parameter '{}'",
                    parameter.name
                ));
                None
            } else {
                Some(evaluated)
            }
        } else {
            parameter.default.clone()
        };
        let Some(value) = value else {
            errors.push(format!(
                "Missing required parameter '{}' on simulation target '{module_name}'",
                parameter.name
            ));
            continue;
        };
        if value.value.integer().is_none() {
            errors.push(format!("Parameter '{}' must be an integer", parameter.name));
        }
        scope.add_param(parameter.name.clone(), value.clone());
        values.push((parameter.name.clone(), value));
    }

    if errors.is_empty() {
        for (name, expression) in constraint_exprs {
            let mut diagnostics = Vec::<EvalDiagnostic>::new();
            let result = evaluate(&expression, &scope, &mut diagnostics);
            if result.is_poisoned()
                || diagnostics
                    .iter()
                    .any(|diagnostic| diagnostic.severity == alchitry_diagnostics::Severity::Error)
            {
                errors.push(format!(
                    "Unable to evaluate constraint for parameter '{name}'"
                ));
            } else if result.value.logical_truth() != crate::value::Bit::B1 {
                errors.push(format!(
                    "Parameter '{name}' does not satisfy its constraint"
                ));
            }
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let environment = ParamEnv::new(db, values);
    let interface = module_interface(db, project, *module, environment).clone();
    Ok((interface, globals.structs))
}

fn project_globals(
    db: &dyn Db,
    project: Project,
    global_ids: &[(String, crate::GlobalId<'_>)],
) -> GlobalScope {
    let mut globals = GlobalScope::default();
    for (_, global) in global_ids {
        let scope = global_scope(db, project, *global);
        globals.global_names.extend(scope.global_names.clone());
        globals.constants.extend(scope.constants.clone());
        globals.enums.extend(scope.enums.clone());
        globals.structs.extend(scope.structs.clone());
    }
    globals
}
